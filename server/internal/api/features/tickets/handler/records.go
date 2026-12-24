package ticketshandler

import (
	"context"
	"encoding/json"
	"errors"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// stored is a record as the store keeps it: its contract value, which the rules read, and its JSON object in
// the stored key order, which a write starts from, so a record keeps the key order the TypeScript server gives it
// (an existing key keeps its place, a new one is appended).
type stored[T any] struct {
	value  *T
	object *jsjson.Object
}

// check fails with the category unless the condition holds, as core's invariant does.
func check(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

func parsed[T any](kind store.Kind, raw json.RawMessage) (stored[T], error) {
	value, err := decode[T](kind, raw)
	if err != nil {
		return stored[T]{}, err
	}
	object, err := record(raw)
	if err != nil {
		return stored[T]{}, err
	}
	return stored[T]{value: value, object: object}, nil
}

// getStored is the record of kind with the id; nil when there is none.
func getStored[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*stored[T], error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	item, err := parsed[T](kind, raw)
	if err != nil {
		return nil, err
	}
	return &item, nil
}

// requireStored is the record of kind with the id; not_found when there is none.
func requireStored[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (stored[T], error) {
	raw, err := c.Store.Require(ctx, kind, id)
	if err != nil {
		return stored[T]{}, err
	}
	return parsed[T](kind, raw)
}

// listStored are the project's records of kind in the store's order; every project's when projectID is nil.
func listStored[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]stored[T], error) {
	raws, err := c.Store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	items := make([]stored[T], 0, len(raws))
	for _, raw := range raws {
		item, err := parsed[T](kind, raw)
		if err != nil {
			return nil, err
		}
		items = append(items, item)
	}
	return items, nil
}

// putStored writes the object as the next revision after expected (0 for a new record) and answers it as
// stored.
func putStored[T any](ctx context.Context, c *platform.Context, kind store.Kind, object *jsjson.Object, expected float64) (stored[T], error) {
	raw, err := c.Store.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
	if err != nil {
		return stored[T]{}, err
	}
	return parsed[T](kind, raw)
}

func values[T any](items []stored[T]) []*T {
	out := make([]*T, len(items))
	for i, item := range items {
		out[i] = item.value
	}
	return out
}

// listValues are the contract values of the project's records of kind, in the store's order.
func listValues[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID string) ([]*T, error) {
	items, err := listStored[T](ctx, c, kind, &projectID)
	if err != nil {
		return nil, err
	}
	return values(items), nil
}

// failureCode is the public category of a failure: its own, or internal_error for any other failure.
func failureCode(err error) string {
	var public *domain.Error
	if errors.As(err, &public) {
		return string(public.Code)
	}
	return string(domain.InternalError)
}

// orNull is a pointer's value, or null for none.
func orNull[T any](value *T) any {
	if value == nil {
		return nil
	}
	return *value
}

// tracker is the ticket selection and write-back settings of a profile's factory definition; nil without one.
func tracker(profile *cstore.Profile) *cstore.ProfileFactoryTracker {
	if profile.Factory == nil {
		return nil
	}
	return profile.Factory.Tracker
}

func isTrue(value *bool) bool { return value != nil && *value }

func inProject(projectID string) *string { return &projectID }
