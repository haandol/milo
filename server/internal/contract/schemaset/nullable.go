package schemaset

import (
	"bytes"
	"encoding/json"
)

// Nullable is a contract field that may be absent and may be null, and keeps the two apart as the TypeScript
// side does: the zero value is absent and is left out of the JSON (with the omitzero tag), Null writes null, and
// a Value writes the value.
type Nullable[T any] struct {
	Present bool
	Null    bool
	Value   T
}

// Of is a present, non-null value.
func Of[T any](value T) Nullable[T] { return Nullable[T]{Present: true, Value: value} }

// Null is a present null.
func Null[T any]() Nullable[T] { return Nullable[T]{Present: true, Null: true} }

// IsZero reports whether the field is absent, so omitzero leaves it out.
func (n Nullable[T]) IsZero() bool { return !n.Present }

// Get answers the value and whether there is one: false when absent or null.
func (n Nullable[T]) Get() (T, bool) { return n.Value, n.Present && !n.Null }

func (n Nullable[T]) MarshalJSON() ([]byte, error) {
	if !n.Present || n.Null {
		return []byte("null"), nil
	}
	return json.Marshal(n.Value)
}

func (n *Nullable[T]) UnmarshalJSON(data []byte) error {
	n.Present = true
	if bytes.Equal(bytes.TrimSpace(data), []byte("null")) {
		n.Null = true
		var zero T
		n.Value = zero
		return nil
	}
	n.Null = false
	return json.Unmarshal(data, &n.Value)
}
