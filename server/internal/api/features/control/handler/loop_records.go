package controlhandler

import (
	"context"
	"encoding/json"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// record is a stored record: its contract value and its JSON object in the stored key order.
type record[T any] = deliveryhandler.Record[T]

func parseRecord[T any](kind store.Kind, raw json.RawMessage) (*record[T], error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	parsed, err := jsjson.ParseBytes(raw)
	object, ok := parsed.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return &record[T]{Value: &value, Object: object}, nil
}

// getRecord is the stored record of kind with the id, nil when there is none.
func getRecord[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*record[T], error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return parseRecord[T](kind, raw)
}

// requireRecord is the stored record of kind with the id; a missing one is not_found.
func requireRecord[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*record[T], error) {
	raw, err := c.Store.Require(ctx, kind, id)
	if err != nil {
		return nil, err
	}
	return parseRecord[T](kind, raw)
}

// listRecords are the stored records of kind, of the project or (nil) of every project, in the store's order.
func listRecords[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]*record[T], error) {
	raws, err := c.Store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	records := make([]*record[T], len(raws))
	for i, raw := range raws {
		if records[i], err = parseRecord[T](kind, raw); err != nil {
			return nil, err
		}
	}
	return records, nil
}

// values are the contract values of records.
func values[T any](records []*record[T]) []*T {
	out := make([]*T, len(records))
	for i, item := range records {
		out[i] = item.Value
	}
	return out
}

// text is a nullable text's value, "" for none.
func text(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}
