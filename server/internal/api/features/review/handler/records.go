package reviewhandler

import (
	"context"
	"encoding/json"
	"math"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

func fail(code domain.Code) error { return domain.NewError(code) }

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

// record is a stored record as its JSON object, in the stored key order.
func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	return object, nil
}

// run is a stored run: its contract value, which the rules read, its JSON object, which evidence copies in its
// stored key order, and its JSON as stored.
type run struct {
	value  *cstore.RunsClass
	object *jsjson.Object
	raw    json.RawMessage
}

func parseRun(raw json.RawMessage) (*run, error) {
	var value cstore.RunsClass
	if err := cstore.Decode("runs", raw, &value); err != nil {
		return nil, err
	}
	object, err := record(raw)
	if err != nil {
		return nil, err
	}
	return &run{value: &value, object: object, raw: raw}, nil
}

func requireRun(ctx context.Context, s platform.StateStore, id string) (*run, error) {
	raw, err := s.Require(ctx, "runs", id)
	if err != nil {
		return nil, err
	}
	return parseRun(raw)
}

func listRuns(ctx context.Context, s platform.StateStore, projectID *string) ([]*run, error) {
	raws, err := s.List(ctx, "runs", projectID)
	if err != nil {
		return nil, err
	}
	runs := make([]*run, len(raws))
	for i, raw := range raws {
		if runs[i], err = parseRun(raw); err != nil {
			return nil, err
		}
	}
	return runs, nil
}

func decodeRecord[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*T, error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

// getObject is the record of kind with the id as its JSON object, nil when there is none.
func getObject(ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*jsjson.Object, error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return record(raw)
}

func listObjects(ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]*jsjson.Object, error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	objects := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		if objects[i], err = record(raw); err != nil {
			return nil, err
		}
	}
	return objects, nil
}

// revision is the record's revision after `after`, as the store keeps its history, nil when there is none.
// The history before the first revision is empty.
func revision(ctx context.Context, s platform.StateStore, kind store.Kind, id, projectID string, after float64) (*jsjson.Object, error) {
	if after < 0 || math.IsNaN(after) || after != math.Trunc(after) {
		return nil, nil
	}
	raws, err := s.Revisions(ctx, kind, id, projectID, int64(after), 1)
	if err != nil || len(raws) == 0 {
		return nil, err
	}
	return record(raws[0])
}

func put(ctx context.Context, s platform.StateStore, kind store.Kind, object *jsjson.Object, expected float64) error {
	_, err := s.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	return err
}

// member is a key's value of a JSON value, following keys as `?.` does: Undefined when a value on the way is no
// object or lacks the key.
func member(value any, keys ...string) any {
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

// nullish reports whether a value is null or undefined.
func nullish(value any) bool {
	if value == nil {
		return true
	}
	_, undefined := value.(jsjson.Undefined)
	return undefined
}

// coalesce is `a ?? b ?? …`: the first value that is neither null nor undefined, else the last.
func coalesce(values ...any) any {
	for _, value := range values[:len(values)-1] {
		if !nullish(value) {
			return value
		}
	}
	return values[len(values)-1]
}

func items(value any) []any {
	list, _ := value.([]any)
	return list
}

// textOf is a value as a template literal writes it.
func textOf(value any) string {
	switch v := value.(type) {
	case string:
		return v
	case float64:
		return jsjson.FormatNumber(v)
	case bool:
		if v {
			return "true"
		}
		return "false"
	case nil:
		return "null"
	case jsjson.Undefined:
		return "undefined"
	}
	return string(jsjson.MustStringify(value))
}

// key is a value as a JavaScript Set or Map tells values apart.
func key(value any) string { return string(jsjson.MustStringify([]any{value})) }

// ordered is a Map's insertion order of runs by key.
type ordered struct {
	keys   []string
	groups map[string][]*run
}

func (o *ordered) add(key string, item *run) {
	if o.groups == nil {
		o.groups = map[string][]*run{}
	}
	if _, ok := o.groups[key]; !ok {
		o.keys = append(o.keys, key)
	}
	o.groups[key] = append(o.groups[key], item)
}

// byCreation orders records by createdAt, then by id with localeCompare, as the review targets order sessions,
// pull requests and feedback.
func byCreation(a, b *jsjson.Object) int {
	left, _ := a.Number("createdAt")
	right, _ := b.Number("createdAt")
	if difference := left - right; difference != 0 && !math.IsNaN(difference) {
		if difference < 0 {
			return -1
		}
		return 1
	}
	return js.LocaleCompare(textOf(member(a, "id")), textOf(member(b, "id")))
}
