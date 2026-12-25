package store

import (
	"context"
	"encoding/json"
	"slices"
	"sync"
)

// GetMany returns the documents of kind with the ids, by id; an id without a document has none.
func (s *Store) GetMany(ctx context.Context, kind Kind, ids []string) (map[string]json.RawMessage, error) {
	unique := slices.Compact(slices.Sorted(slices.Values(ids)))
	values, failures := make([]json.RawMessage, len(unique)), make([]error, len(unique))
	slots := make(chan struct{}, parallelReads)
	var reads sync.WaitGroup
	for i, id := range unique {
		slots <- struct{}{}
		reads.Go(func() {
			defer func() { <-slots }()
			values[i], failures[i] = s.Get(ctx, kind, id)
		})
	}
	reads.Wait()
	found := map[string]json.RawMessage{}
	for i, id := range unique {
		if failures[i] != nil {
			return nil, failures[i]
		}
		if values[i] != nil {
			found[id] = values[i]
		}
	}
	return found, nil
}
