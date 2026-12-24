// Package requestshandler holds the requests feature's services: recording requests and their answers,
// reviewing and revising decisions, the premises a request's analysis rests on, the decision scope and basis
// rules, the split of a request into subtasks, and the meaning and model checks that send analysed work back to
// confirmation. Every service works through the shared platform.Context.
package requestshandler

import (
	"context"
	"encoding/json"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Stored is a record as the store keeps it: its contract value, which the rules read, and its JSON object in
// the stored key order, which a write starts from so a record keeps the key order the TypeScript server gives
// it (an existing key keeps its place, a new one is appended).
type Stored[T any] struct {
	Value  *T
	Object *jsjson.Object
}

// The records the request services read and write.
type (
	Request  = Stored[cstore.WorkRequest]
	Decision = Stored[cstore.Decision]
	Run      = Stored[cstore.RunsClass]
	Ontology = Stored[cstore.Ontology]
)

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// parseRecord reads a stored record of kind as its contract value and its JSON object.
func parseRecord[T any](kind store.Kind, raw json.RawMessage) (Stored[T], error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return Stored[T]{}, err
	}
	parsed, err := jsjson.ParseBytes(raw)
	object, ok := parsed.(*jsjson.Object)
	if err != nil || !ok {
		return Stored[T]{}, fail(domain.InternalError)
	}
	return Stored[T]{Value: &value, Object: object}, nil
}

// requireRecord is the record of kind with the id; not_found when there is none.
func requireRecord[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (Stored[T], error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return Stored[T]{}, err
	}
	return parseRecord[T](kind, raw)
}

// getRecord is the record of kind with the id, nil when there is none.
func getRecord[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*Stored[T], error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	record, err := parseRecord[T](kind, raw)
	if err != nil {
		return nil, err
	}
	return &record, nil
}

// listRecords are the project's records of kind in the store's order; every project's when projectID is nil.
func listRecords[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]Stored[T], error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	records := make([]Stored[T], 0, len(raws))
	for _, raw := range raws {
		record, err := parseRecord[T](kind, raw)
		if err != nil {
			return nil, err
		}
		records = append(records, record)
	}
	return records, nil
}

// putRecord writes the object as the next revision after expected (0 for a new record) and answers it as
// stored.
func putRecord[T any](ctx context.Context, s platform.StateStore, kind store.Kind, object *jsjson.Object, expected float64) (Stored[T], error) {
	raw, err := s.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return Stored[T]{}, err
	}
	return parseRecord[T](kind, raw)
}

// values are the contract values of records, in order.
func values[T any](records []Stored[T]) []*T {
	out := make([]*T, len(records))
	for i, record := range records {
		out[i] = record.Value
	}
	return out
}

// member is an object's member, jsjson.Undefined when it has none.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// orNull is a value with undefined as null, as `value ?? null` gives for a value that is not null.
func orNull(value any) any {
	if _, ok := value.(jsjson.Undefined); ok {
		return nil
	}
	return value
}

// stringValues is a list of strings as a JSON list.
func stringValues(items []string) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = item
	}
	return out
}

// str is a nullable string as a JSON value.
func str(value *string) any {
	if value == nil {
		return nil
	}
	return *value
}

// text is the string a nullable string holds, "" for none.
func text(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

// truthyString reports whether a nullable string field holds a non-empty string, as JavaScript reads it.
func truthyString[T ~string](value cstore.Nullable[T]) bool {
	item, ok := value.Get()
	return ok && item != ""
}

// inProject is a project id as the store's list takes it.
func inProject(id string) *string { return &id }

// orderedSet is a set that remembers the order its members were first added, as a JavaScript Set does.
type orderedSet struct {
	members map[string]bool
	order   []string
}

func newOrderedSet(items ...string) *orderedSet {
	s := &orderedSet{members: map[string]bool{}}
	for _, item := range items {
		s.add(item)
	}
	return s
}

func (s *orderedSet) add(value string) {
	if !s.members[value] {
		s.members[value] = true
		s.order = append(s.order, value)
	}
}

func (s *orderedSet) has(value string) bool { return s.members[value] }

// uniqueStrings reports whether no value repeats.
func uniqueStrings(items []string) bool { return len(newOrderedSet(items...).order) == len(items) }

func contains[T comparable](items []T, value T) bool {
	for _, item := range items {
		if item == value {
			return true
		}
	}
	return false
}
