package runshandler

import (
	_ "embed"
	"sync"

	"github.com/haandol/milo/server/internal/jsjson"
)

// candidateShapes are the shapes of the runtime contract's candidate document and the documents it refers to, by
// document name: the object members in the order the contract's schemas state them, with their defaults
// (candidate_shape_test.go derives it from server/internal/contract/runtime/schema and checks it is current).
//
// A shape is null for a value without members; {"object": [[key, shape, default?], ...]}; {"array": shape};
// {"union": [shape, ...]}; or {"ref": name}.
//
//go:embed candidate_shape.json
var candidateShapesJSON []byte

var candidateShapes = sync.OnceValue(func() *jsjson.Object {
	value, err := jsjson.ParseBytes(candidateShapesJSON)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
})

// parsedCandidate is a candidate the contract's schema accepts as core's candidateSchema.parse answers it: every
// object's members in the order the schema states them, a member the schema defaults (a change's executable)
// set to its default when absent. The candidate is not changed.
func parsedCandidate(candidate *jsjson.Object) *jsjson.Object {
	root, _ := candidateShapes().Get("candidate")
	parsed, _ := shaped(candidate, root).(*jsjson.Object)
	return parsed
}

// shaped is a value read by the shape: what parsing it with the schema the shape describes answers.
func shaped(value, shape any) any {
	object, isShape := shape.(*jsjson.Object)
	if !isShape || object == nil {
		return value
	}
	if name, ok := object.String("ref"); ok {
		next, _ := candidateShapes().Get(name)
		return shaped(value, next)
	}
	if items, ok := object.Get("array"); ok {
		list, isList := value.([]any)
		if !isList {
			return value
		}
		out := make([]any, len(list))
		for i, item := range list {
			out[i] = shaped(item, items)
		}
		return out
	}
	if alternatives, ok := object.Get("union"); ok {
		return shaped(value, shapeFor(value, alternatives.([]any)))
	}
	members, ok := object.Get("object")
	input, isObject := value.(*jsjson.Object)
	if !ok || !isObject || input == nil {
		return value
	}
	out := jsjson.Obj()
	for _, item := range members.([]any) {
		entry := item.([]any)
		key := entry[0].(string)
		if member, present := input.Get(key); present {
			out.Set(key, shaped(member, entry[1]))
		} else if len(entry) > 2 {
			out.Set(key, entry[2])
		}
	}
	return out
}

// shapeFor is the alternative of a union a value reads as: the object whose constant kind it has, otherwise the
// first object whose members include each of the value's, otherwise none (a value without members).
func shapeFor(value any, alternatives []any) any {
	input, isObject := value.(*jsjson.Object)
	if !isObject || input == nil {
		return nil
	}
	resolve := func(shape any) *jsjson.Object {
		for {
			object, _ := shape.(*jsjson.Object)
			if object == nil {
				return nil
			}
			name, ok := object.String("ref")
			if !ok {
				return object
			}
			shape, _ = candidateShapes().Get(name)
		}
	}
	kind, _ := input.Get("kind")
	var fallback any
	for _, alternative := range alternatives {
		object := resolve(alternative)
		members, ok := object.Get("object")
		if !ok {
			continue
		}
		keys := map[string]bool{}
		for _, item := range members.([]any) {
			entry := item.([]any)
			keys[entry[0].(string)] = true
			if constant, ok := entry[1].(*jsjson.Object); ok && entry[0] == "kind" {
				if want, ok := constant.Get("const"); ok && want == kind {
					return object
				}
			}
		}
		fits := true
		for _, key := range input.Keys() {
			fits = fits && keys[key]
		}
		if fits && fallback == nil {
			fallback = object
		}
	}
	return fallback
}
