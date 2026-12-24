package main

import (
	"context"
	"encoding/json"
	"sync"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// guardedStore is the canonical store as the fixture's controls bend it: a comparison an exhausted project
// starts begins with its allowance spent, and while a project's definition is late no observation of its
// product definition is recorded.
type guardedStore struct {
	*store.Store
	mu        sync.Mutex
	exhausted map[string]bool
	late      map[string]bool
}

func (s *guardedStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	record := object(value)
	projectID := str(record, "projectId")
	s.mu.Lock()
	exhausted, late := s.exhausted[projectID], s.late[projectID]
	s.mu.Unlock()
	switch {
	case kind == "benchmarks" && expected == 0 && exhausted:
		if limits := obj(record, "budget", "limits"); limits != nil {
			limits.Set("activeMs", 0)
			value = jsjson.MustStringify(record)
		}
	case kind == "factoryDefinitions" && late && str(record, "goal") == "product":
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return s.Store.Put(ctx, kind, value, expected)
}
