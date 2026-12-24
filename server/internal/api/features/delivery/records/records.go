// Package deliveryrecords reads and writes the records delivery, landing and review automation keep, as the
// delivery service keeps them: each with its contract value, which the rules read, and its JSON object in the
// stored key order, which a write starts from. It also holds the JSON value helpers those services share.
package deliveryrecords

import (
	"context"
	"encoding/json"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Record is a record as the store keeps it: its contract value, which the rules read, and its JSON object in the
// stored key order, which a write starts from, so a record keeps the key order the TypeScript server gives it
// (an existing key keeps its place, a new one is appended).
type Record[T any] struct {
	Value  *T
	Object *jsjson.Object
}

// Parse reads a stored record of kind.
func Parse[T any](kind store.Kind, raw json.RawMessage) (*Record[T], error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	parsed, err := jsjson.ParseBytes(raw)
	object, ok := parsed.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return &Record[T]{Value: &value, Object: object}, nil
}

// Get is the stored record of kind with the id, nil when there is none.
func Get[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*Record[T], error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return Parse[T](kind, raw)
}

// Require is the stored record of kind with the id; a missing one is not_found.
func Require[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*Record[T], error) {
	raw, err := c.Store.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return Parse[T](kind, raw)
}

// RequireValue is the contract value of Require.
func RequireValue[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*T, error) {
	record, err := Require[T](ctx, c, kind, id)
	if err != nil {
		return nil, err
	}
	return record.Value, nil
}

// List are the project's records of kind, in the store's order; nil for projectID lists every project's.
func List[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]*Record[T], error) {
	raws, err := c.Store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	records := make([]*Record[T], len(raws))
	for i, raw := range raws {
		if records[i], err = Parse[T](kind, raw); err != nil {
			return nil, err
		}
	}
	return records, nil
}

// ListValues are the contract values of List.
func ListValues[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]*T, error) {
	records, err := List[T](ctx, c, kind, projectID)
	if err != nil {
		return nil, err
	}
	values := make([]*T, len(records))
	for i, record := range records {
		values[i] = record.Value
	}
	return values, nil
}

// Put stores object as the next revision after expected and answers it as stored.
func Put[T any](ctx context.Context, c *platform.Context, kind store.Kind, object *jsjson.Object, expected float64) (*Record[T], error) {
	raw, err := c.Store.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return nil, err
	}
	return Parse[T](kind, raw)
}

// JSONValue is a contract value as a JSON value in its generated type's field order.
func JSONValue(value any) any {
	raw, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	parsed, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return parsed
}

// DecodeJSON reads a JSON value into a contract value.
func DecodeJSON(value any, into any) error { return json.Unmarshal(jsjson.MustStringify(value), into) }

// Member is a key's value of a JSON value, following keys as `?.` does: Undefined when a value on the way is no
// object or lacks the key.
func Member(value any, keys ...string) any {
	for _, key := range keys {
		object, ok := value.(*jsjson.Object)
		if !ok || object == nil {
			return jsjson.Undefined{}
		}
		next, has := object.Get(key)
		if !has {
			return jsjson.Undefined{}
		}
		value = next
	}
	return value
}

// Nullish reports whether a JSON value is null or undefined.
func Nullish(value any) bool {
	if value == nil {
		return true
	}
	_, undefined := value.(jsjson.Undefined)
	return undefined
}

// StringValues is a list of strings as a JSON list.
func StringValues(list []string) []any {
	values := make([]any, len(list))
	for i, item := range list {
		values[i] = item
	}
	return values
}

// Texts are the strings of a JSON list.
func Texts(value any) []string {
	items, _ := value.([]any)
	out := []string{}
	for _, item := range items {
		if s, ok := item.(string); ok {
			out = append(out, s)
		}
	}
	return out
}

// Unique is a list without repeats, each kept at its first place, as `[...new Set(list)]` gives.
func Unique(list []string) []string {
	result := []string{}
	for _, item := range list {
		if !slices.Contains(result, item) {
			result = append(result, item)
		}
	}
	return result
}
