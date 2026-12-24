package runtimeplatform

import (
	"fmt"
	"reflect"
	"strings"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The runtime contract's inputs, by the Go types `pnpm contracts` generates from it.
var (
	workInputType   = reflect.TypeFor[rt.RuntimeWorkInput]()
	runtimeInput    = reflect.TypeFor[rt.RuntimeInput]()
	discardHookType = reflect.TypeFor[rt.DiscardHook]()
	schemasetPath   = reflect.TypeFor[schemaset.Rule]().PkgPath()
)

// withheld are the keys the runtime contract defines that the control service does not send yet: a control
// step may send work to the previous Code Runtime image during a release or after a rollback, and that image
// refuses a key it does not know. A check's kind never changes how the check runs, and the runtime ignores it.
// The UI test lane is report-only: until every runtime image knows it, a profile's uiTest and a run's fixed UI
// tests stay with the control service, so no evaluation runs the lane and none reports UI tests to fix. The one
// exception is CurrentInputs, for a development runtime built from the same tree as the control service.
var withheld = map[reflect.Type][]string{
	reflect.TypeFor[rt.Check]():            {"kind"},
	reflect.TypeFor[rt.FactorySettings]():  {"uiTest"},
	reflect.TypeFor[rt.RuntimeWorkInput](): {"evaluationUiTests"},
}

// The keys of each kind of runtime input; the generated RuntimeInput holds the fields of every kind.
var inputKinds = map[string][]string{
	"perform": {"kind", "work"},
	"assess":  {"kind", "snapshot", "pull", "rubric", "ontology", "request", "behaviors", "remainingMs"},
	"check":   {"kind", "snapshot", "checks", "tools", "toolsTimeoutMs", "remainingMs"},
}

// InputProjection is what of each input the control service sends the Code Runtime. The zero value,
// ReleaseInputs, withholds the keys a previous runtime image may not know (see withheld); CurrentInputs sends
// every key the runtime contract defines, which only a runtime of the control service's own build may be sent:
// the development installation that builds both from one tree and binds them to that build's revision (see
// config.RuntimeInputs).
type InputProjection struct{ current bool }

var (
	// ReleaseInputs withhold what a previous runtime image may not know; every installation sends these.
	ReleaseInputs = InputProjection{}
	// CurrentInputs send every key the runtime contract defines, for a runtime of the same build.
	CurrentInputs = InputProjection{current: true}
)

// withholds are the keys of t the projection does not send.
func (p InputProjection) withholds(t reflect.Type) []string {
	if p.current {
		return nil
	}
	return withheld[t]
}

// Work is one code work input as the runtime contract defines it, run, project and review evidence included
// (see contractShape).
func (p InputProjection) Work(work any) any { return p.contractShape(workInputType, work) }

// Review is a pull request review task as the runtime contract defines an `assess` input, without its kind;
// its `scope` stays, last, for the runner's own checks (see contractShape).
func (p InputProjection) Review(review *jsjson.Object) *jsjson.Object {
	return p.contractTask("assess", review)
}

// Check is a development-check task for a fixed head as the runtime contract defines a `check` input, without
// its kind; its `scope` stays, last (see contractShape).
func (p InputProjection) Check(check *jsjson.Object) *jsjson.Object {
	return p.contractTask("check", check)
}

// DiscardHook is a workspace removal's hook as the runtime contract defines it (see contractShape); null stays
// null.
func (p InputProjection) DiscardHook(hook any) any { return p.contractShape(discardHookType, hook) }

// RuntimeInput is a whole runtime input as the runtime contract defines it, by its kind (`perform`, `assess`
// or `check`); an input of another kind, or of none, is answered unchanged.
func (p InputProjection) RuntimeInput(input any) any {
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
		if !contains(keys, key) {
			continue
		}
		if field, ok := fieldType(runtimeInput, key); ok {
			kept.Set(key, p.contractShape(field, value))
		}
	}
	return kept
}

// ContractWork is ReleaseInputs.Work.
func ContractWork(work any) any { return ReleaseInputs.Work(work) }

// ContractReview is ReleaseInputs.Review.
func ContractReview(review *jsjson.Object) *jsjson.Object { return ReleaseInputs.Review(review) }

// ContractCheck is ReleaseInputs.Check.
func ContractCheck(check *jsjson.Object) *jsjson.Object { return ReleaseInputs.Check(check) }

// ContractDiscardHook is ReleaseInputs.DiscardHook.
func ContractDiscardHook(hook any) any { return ReleaseInputs.DiscardHook(hook) }

// ContractRuntimeInput is ReleaseInputs.RuntimeInput.
func ContractRuntimeInput(input any) any { return ReleaseInputs.RuntimeInput(input) }

func (p InputProjection) contractTask(kind string, task *jsjson.Object) *jsjson.Object {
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
	shaped, ok := p.RuntimeInput(input).(*jsjson.Object)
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
// order, so a value the contract refuses is still refused by it; only keys it does not define go, and the keys
// the projection withholds (see withholds). A value of another kind than its type (an array for an object, an
// object for a text) is answered unchanged, for the contract to refuse.
func (p InputProjection) contractShape(t reflect.Type, value any) any {
	switch value.(type) {
	case *jsjson.Object, []any:
	default:
		return value
	}
	for t.Kind() == reflect.Pointer {
		t = t.Elem()
	}
	if element, ok := nullable(t); ok {
		return p.contractShape(element, value)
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
				kept.Set(key, p.contractShape(entry, item))
			}
			return kept
		}
		list, ok := value.([]any)
		if !ok {
			return value
		}
		shaped := make([]any, len(list))
		for i, item := range list {
			shaped[i] = p.contractShape(t.Elem(), item)
		}
		return shaped
	case reflect.Struct:
		object, ok := value.(*jsjson.Object)
		if !ok {
			return value
		}
		kept := jsjson.NewObject()
		for _, key := range object.Keys() {
			if contains(p.withholds(t), key) {
				continue
			}
			if field, ok := fieldType(t, key); ok {
				item, _ := object.Get(key)
				kept.Set(key, p.contractShape(field, item))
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

func contains(keys []string, key string) bool {
	for _, k := range keys {
		if k == key {
			return true
		}
	}
	return false
}
