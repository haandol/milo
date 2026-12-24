// Package jsjson reads and writes JSON as JavaScript's JSON.parse and JSON.stringify do, so the server answers
// and stores the bytes JavaScript would.
//
// A JSON value is nil (null), bool, float64 (every number), string, []any or *Object. Strings are JavaScript
// strings kept as WTF-8: valid UTF-8, except that a lone UTF-16 surrogate is kept as its three-byte encoding, so
// a string read from JSON is written back exactly. An Object keeps its keys in JavaScript's property order:
// keys that are array indices first, in ascending order, then the others in the order they were first set.
//
// Stringify also writes Go integers and floats (as JavaScript numbers), []string, Undefined (left out of an
// object, null in an array) and json.RawMessage (read and written again, as a JavaScript value would be).
package jsjson

import (
	"sort"
	"strconv"
)

// Undefined is JavaScript's undefined: an object member with this value is left out, an array element is null.
type Undefined struct{}

// Object is a JavaScript object of JSON values.
type Object struct {
	keys   []string
	values map[string]any
}

// NewObject returns an empty object.
func NewObject() *Object { return &Object{values: map[string]any{}} }

// Texts are values of a string type as a JSON array of strings.
func Texts[T ~string](values []T) []any {
	items := make([]any, len(values))
	for i, value := range values {
		items[i] = string(value)
	}
	return items
}

// Obj returns an object with the key and value pairs set in order: Obj("a", 1, "b", true).
func Obj(pairs ...any) *Object {
	if len(pairs)%2 != 0 {
		panic("jsjson: Obj needs key and value pairs")
	}
	o := NewObject()
	for i := 0; i < len(pairs); i += 2 {
		o.Set(pairs[i].(string), pairs[i+1])
	}
	return o
}

// Set sets the key's value, as an assignment does: a key the object has keeps its place.
func (o *Object) Set(key string, value any) *Object {
	if _, ok := o.values[key]; !ok {
		o.keys = append(o.keys, key)
	}
	o.values[key] = value
	return o
}

// Get returns the key's value and whether the object has the key.
func (o *Object) Get(key string) (any, bool) {
	if o == nil {
		return nil, false
	}
	value, ok := o.values[key]
	return value, ok
}

// Has reports whether the object has the key.
func (o *Object) Has(key string) bool {
	_, ok := o.Get(key)
	return ok
}

// Delete removes the key.
func (o *Object) Delete(key string) {
	if _, ok := o.values[key]; !ok {
		return
	}
	delete(o.values, key)
	for i, k := range o.keys {
		if k == key {
			o.keys = append(o.keys[:i:i], o.keys[i+1:]...)
			break
		}
	}
}

// Len is the number of keys.
func (o *Object) Len() int {
	if o == nil {
		return 0
	}
	return len(o.keys)
}

// Keys are the object's keys in JavaScript's property order.
func (o *Object) Keys() []string {
	if o == nil {
		return nil
	}
	var indices, names []string
	for _, key := range o.keys {
		if isArrayIndex(key) {
			indices = append(indices, key)
		} else {
			names = append(names, key)
		}
	}
	if len(indices) == 0 {
		return names
	}
	sort.Slice(indices, func(i, j int) bool {
		a, _ := strconv.ParseUint(indices[i], 10, 32)
		b, _ := strconv.ParseUint(indices[j], 10, 32)
		return a < b
	})
	return append(indices, names...)
}

// Clone is a shallow copy, as {...object} makes.
func (o *Object) Clone() *Object {
	c := &Object{keys: append([]string(nil), o.keys...), values: make(map[string]any, len(o.values))}
	for k, v := range o.values {
		c.values[k] = v
	}
	return c
}

// String returns the key's value when it is a string.
func (o *Object) String(key string) (string, bool) {
	value, _ := o.Get(key)
	s, ok := value.(string)
	return s, ok
}

// Number returns the key's value when it is a number.
func (o *Object) Number(key string) (float64, bool) {
	value, _ := o.Get(key)
	n, ok := value.(float64)
	return n, ok
}

// Object returns the key's value when it is an object.
func (o *Object) Object(key string) (*Object, bool) {
	value, _ := o.Get(key)
	n, ok := value.(*Object)
	return n, ok && n != nil
}

// isArrayIndex reports whether key is a canonical array index (0 to 2^32-2), which JavaScript orders first.
func isArrayIndex(key string) bool {
	if key == "" || len(key) > 10 || (len(key) > 1 && key[0] == '0') {
		return false
	}
	for i := 0; i < len(key); i++ {
		if key[i] < '0' || key[i] > '9' {
			return false
		}
	}
	n, err := strconv.ParseUint(key, 10, 64)
	return err == nil && n < 1<<32-1
}

// Truthy reports whether a JSON value is truthy as JavaScript judges it.
func Truthy(value any) bool {
	switch v := value.(type) {
	case nil, Undefined:
		return false
	case bool:
		return v
	case float64:
		return v != 0 && v == v
	case string:
		return v != ""
	default:
		return true
	}
}
