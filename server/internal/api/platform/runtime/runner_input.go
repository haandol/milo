package runtimeplatform

import (
	"fmt"
	"reflect"
	"slices"
	"strings"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The runtime contract's inputs, by the Go types `bun run contracts` generates from it.
var (
	workInputType   = reflect.TypeFor[rt.RuntimeWorkInput]()
	runtimeInput    = reflect.TypeFor[rt.RuntimeInput]()
	discardHookType = reflect.TypeFor[rt.DiscardHook]()
	schemasetPath   = reflect.TypeFor[schemaset.Rule]().PkgPath()
)

// The keys of each kind of runtime input; the generated RuntimeInput holds the fields of every kind.
var inputKinds = map[string][]string{
	"perform": {"kind", "work"},
	"assess":  {"kind", "snapshot", "pull", "rubric", "ontology", "request", "behaviors", "remainingMs"},
	"check":   {"kind", "snapshot", "checks", "tools", "toolsTimeoutMs", "remainingMs"},
}

// ContractWork is one code work input as the runtime contract defines it, run, project and review evidence included
// (see contractShape).
func ContractWork(work any) any { return contractShape(workInputType, work) }

// ContractReview is a pull request review task as the runtime contract defines an `assess` input, without its kind;
// its `scope` stays, last, for the runner's own checks (see contractShape).
func ContractReview(review *jsjson.Object) *jsjson.Object {
	return contractTask("assess", review)
}

// ContractCheck is a development-check task for a fixed head as the runtime contract defines a `check` input, without
// its kind; its `scope` stays, last (see contractShape).
func ContractCheck(check *jsjson.Object) *jsjson.Object {
	return contractTask("check", check)
}

// ContractDiscardHook is a workspace removal's hook as the runtime contract defines it (see contractShape); null stays
// null.
func ContractDiscardHook(hook any) any { return contractShape(discardHookType, hook) }

// ContractRuntimeInput is a whole runtime input as the runtime contract defines it, by its kind (`perform`, `assess`
// or `check`); an input of another kind, or of none, is answered unchanged.
func ContractRuntimeInput(input any) any {
	object, ok := input.(*jsjson.Object)
	if !ok {
		return input
	}
	kind, _ := object.Get("kind")
	name, _ := kind.(string)
	keys, ok := inputKinds[name]
	if !ok {
		return input
	}
	kept := jsjson.NewObject()
	for _, key := range object.Keys() {
		value, _ := object.Get(key)
		if !slices.Contains(keys, key) {
			continue
		}
		if field, ok := fieldType(runtimeInput, key); ok {
			kept.Set(key, contractShape(field, value))
		}
	}
	return kept
}

func contractTask(kind string, task *jsjson.Object) *jsjson.Object {
	input := jsjson.Obj("kind", kind)
	var scope any = jsjson.Undefined{}
	for _, key := range task.Keys() {
		value, _ := task.Get(key)
		if key == "scope" {
			scope = value
			continue
		}
		input.Set(key, value)
	}
	shaped, ok := ContractRuntimeInput(input).(*jsjson.Object)
	if !ok {
		shaped = input
	}
	shaped = shaped.Clone()
	shaped.Delete("kind")
	return shaped.Set("scope", scope)
}

// contractShape is value with only what the contract type defines, at every depth: an object keeps the keys
// its type has a field for, a record keeps every key, which its value type then shapes, through lists,
// optional and nullable values. Values themselves are never changed or completed, and keys stay in their
// order, so a value the contract refuses is still refused by it; only keys it does not define go. A value of another kind than its type (an array for an object, an
// object for a text) is answered unchanged, for the contract to refuse.
func contractShape(t reflect.Type, value any) any {
	switch value.(type) {
	case *jsjson.Object, []any:
	default:
		return value
	}
	for t.Kind() == reflect.Pointer {
		t = t.Elem()
	}
	if element, ok := nullable(t); ok {
		return contractShape(element, value)
	}
	switch t.Kind() {
	case reflect.Slice:
		if entry, ok := recordEntry(t); ok {
			object, isObject := value.(*jsjson.Object)
			if !isObject {
				return value
			}
			kept := jsjson.NewObject()
			for _, key := range object.Keys() {
				item, _ := object.Get(key)
				kept.Set(key, contractShape(entry, item))
			}
			return kept
		}
		list, ok := value.([]any)
		if !ok {
			return value
		}
		shaped := make([]any, len(list))
		for i, item := range list {
			shaped[i] = contractShape(t.Elem(), item)
		}
		return shaped
	case reflect.Struct:
		object, ok := value.(*jsjson.Object)
		if !ok {
			return value
		}
		kept := jsjson.NewObject()
		for _, key := range object.Keys() {
			if field, ok := fieldType(t, key); ok {
				item, _ := object.Get(key)
				kept.Set(key, contractShape(field, item))
			}
		}
		return kept
	case reflect.String, reflect.Bool, reflect.Int, reflect.Int64, reflect.Float64:
		// A scalar meets an object value only when the value is wrong; the contract refuses it as it is.
		return value
	}
	panic(fmt.Sprintf("the runtime contract uses a %s type the input projection does not handle", t.Kind()))
}

// fieldType is the type of the struct's field whose JSON name is key.
func fieldType(t reflect.Type, key string) (reflect.Type, bool) {
	for i := range t.NumField() {
		field := t.Field(i)
		name, _, _ := strings.Cut(field.Tag.Get("json"), ",")
		if name == key && field.IsExported() {
			return field.Type, true
		}
	}
	return nil, false
}

// nullable is the value type of a schemaset.Nullable.
func nullable(t reflect.Type) (reflect.Type, bool) {
	if t.Kind() != reflect.Struct || t.PkgPath() != schemasetPath || !strings.HasPrefix(t.Name(), "Nullable[") {
		return nil, false
	}
	field, _ := t.FieldByName("Value")
	return field.Type, true
}

// recordEntry is the value type of a schemaset.Record.
func recordEntry(t reflect.Type) (reflect.Type, bool) {
	element := t.Elem()
	if element.Kind() != reflect.Struct || element.PkgPath() != schemasetPath || !strings.HasPrefix(element.Name(), "Entry[") {
		return nil, false
	}
	field, _ := element.FieldByName("Value")
	return field.Type, true
}
