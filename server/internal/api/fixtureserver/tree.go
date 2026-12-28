package main

import (
	"github.com/haandol/milo/server/internal/jsjson"
)

// at is the value at a path of object keys, nil when one is missing.
func at(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok || object == nil {
			return nil
		}
		next, ok := object.Get(key)
		if !ok {
			return nil
		}
		if _, undefined := next.(jsjson.Undefined); undefined {
			return nil
		}
		value = next
	}
	return value
}

// obj is the object at a path, nil when it is none.
func obj(value any, path ...string) *jsjson.Object {
	object, _ := at(value, path...).(*jsjson.Object)
	return object
}

// list is the array at a path, nil when it is none.
func list(value any, path ...string) []any {
	items, _ := at(value, path...).([]any)
	return items
}

// str is the string at a path, "" when it is none.
func str(value any, path ...string) string {
	text, _ := at(value, path...).(string)
	return text
}

// num is the number at a path and whether there is one.
func num(value any, path ...string) (float64, bool) {
	number, ok := at(value, path...).(float64)
	return number, ok
}

// deep is a deep copy of a JSON value.
func deep(value any) any {
	if value == nil {
		return nil
	}
	parsed, err := jsjson.ParseBytes(jsjson.MustStringify(value))
	if err != nil {
		panic(err)
	}
	return parsed
}

// spread is a copy of an object with the pairs set over it, as `{ ...object, key: value }` makes it.
func spread(object *jsjson.Object, pairs ...any) *jsjson.Object {
	copied, _ := deep(object).(*jsjson.Object)
	if copied == nil {
		copied = jsjson.NewObject()
	}
	for i := 0; i+1 < len(pairs); i += 2 {
		copied.Set(pairs[i].(string), pairs[i+1])
	}
	return copied
}

// mapped are the items with f applied.
func mapped(items []any, f func(item any) any) []any {
	result := make([]any, 0, len(items))
	for _, item := range items {
		result = append(result, f(item))
	}
	return result
}

// filtered are the items f keeps.
func filtered(items []any, f func(item any) bool) []any {
	result := []any{}
	for _, item := range items {
		if f(item) {
			result = append(result, item)
		}
	}
	return result
}

// unique are the strings without repeats, in their first order.
func unique(items []any) []any {
	seen := map[string]bool{}
	result := []any{}
	for _, item := range items {
		key := string(jsjson.MustStringify(item))
		if !seen[key] {
			seen[key] = true
			result = append(result, item)
		}
	}
	return result
}

// strings are the string values of items.
func stringsOf(items []any) []string {
	result := []string{}
	for _, item := range items {
		if text, ok := item.(string); ok {
			result = append(result, text)
		}
	}
	return result
}
