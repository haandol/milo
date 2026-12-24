package forge

import (
	"math"

	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// encoder encodes several components and keeps the first refusal.
type encoder struct{ err error }

func (e *encoder) enc(s string) string {
	out, err := js.EncodeURIComponent(s)
	if err != nil && e.err == nil {
		e.err = err
	}
	return out
}

// member is item[key] as JavaScript reads a property of a provider list item: an object's member (Undefined
// when absent), Undefined for another primitive, and a failure for null or undefined.
func member(item any, key string) (any, error) {
	switch v := item.(type) {
	case *jsjson.Object:
		return values.Member(v, key), nil
	case nil, jsjson.Undefined:
		return nil, values.ErrShape
	}
	return jsjson.Undefined{}, nil
}

// childOf is the json-values child of a provider list item that may not be an object.
func childOf(item any, key string) (*jsjson.Object, error) {
	switch v := item.(type) {
	case *jsjson.Object:
		return values.Child(v, key)
	case nil, jsjson.Undefined:
		return nil, values.ErrShape
	}
	return jsjson.NewObject(), nil
}

// includes is Array.prototype.includes (SameValueZero) over a JSON list.
func includes(list []any, value any) bool {
	for _, item := range list {
		if js.StrictEqual(item, value) {
			return true
		}
		x, ok1 := item.(float64)
		y, ok2 := value.(float64)
		if ok1 && ok2 && math.IsNaN(x) && math.IsNaN(y) {
			return true
		}
	}
	return false
}

func isString(value any) bool {
	_, ok := value.(string)
	return ok
}

func isNumber(value any) bool {
	_, ok := value.(float64)
	return ok
}

func isList(value any) bool {
	_, ok := value.([]any)
	return ok
}

// orElse is `value ?? fallback`.
func orElse(value, fallback any) any {
	if values.IsNullish(value) {
		return fallback
	}
	return value
}

// ordered is a JavaScript Map from string keys: a key set again keeps its first place and takes the new value.
type ordered[V any] struct {
	keys   []string
	values map[string]V
}

func newOrdered[V any]() *ordered[V] { return &ordered[V]{values: map[string]V{}} }

func (m *ordered[V]) set(key string, value V) {
	if _, ok := m.values[key]; !ok {
		m.keys = append(m.keys, key)
	}
	m.values[key] = value
}

func (m *ordered[V]) list() []V {
	out := make([]V, 0, len(m.keys))
	for _, key := range m.keys {
		out = append(out, m.values[key])
	}
	return out
}
