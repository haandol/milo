package platform

import (
	"context"
	"encoding/json"
	"strings"
	"sync"

	"github.com/haandol/milo/server/internal/store"
)

// TickStore is the part of the canonical store a tick snapshot wraps.
type TickStore interface {
	List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error)
	Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error)
	Atomic(ctx context.Context, operation func(ctx context.Context) error) error
}

var _ TickStore = (*store.Store)(nil)

// snapshotKinds are the canonical work list a tick reads again and again. Other kinds — runtime executions,
// which the runner writes through a store of its own, among them — are always read from the store.
var snapshotKinds = map[store.Kind]bool{
	"runs": true, "requests": true, "pulls": true, "operations": true, "projects": true,
	"eventConnections": true, "controlJobs": true, "factoryDefinitions": true,
}

// snapshot is the lists one tick read, by kind and scope, while the tick runs.
type snapshot struct {
	mu    sync.Mutex
	open  bool
	lists map[string][]json.RawMessage
}

type snapshotKey struct{}
type transactionKey struct{}

func listKey(kind store.Kind, projectID *string) string {
	scope := "*"
	if projectID != nil {
		scope = *projectID
	}
	return string(kind) + "\x00" + scope
}

func copyList(values []json.RawMessage) []json.RawMessage {
	copied := make([]json.RawMessage, len(values))
	for i, value := range values {
		copied[i] = append(json.RawMessage(nil), value...)
	}
	return copied
}

// SnapshotStore wraps a store so a dispatcher tick reads the canonical work list — runs, requests, pull requests,
// operations and the like — once and drives itself from that snapshot instead of listing again for each decision
// (as Symphony's tick works from its state snapshot). Outside a tick (see Reading), and inside any transaction
// opened through it, it is the store itself; work started during a tick that goes on after it reads the store
// itself as well. A list answered from the snapshot is a copy, so no caller changes what the next one reads.
// Transactions must be opened with its Atomic for their reads to bypass the snapshot.
type SnapshotStore struct {
	store TickStore
}

// NewSnapshotStore wraps the store.
func NewSnapshotStore(store TickStore) *SnapshotStore { return &SnapshotStore{store: store} }

func current(ctx context.Context) *snapshot {
	if inTransaction, _ := ctx.Value(transactionKey{}).(bool); inTransaction {
		return nil
	}
	active, _ := ctx.Value(snapshotKey{}).(*snapshot)
	if active == nil {
		return nil
	}
	active.mu.Lock()
	defer active.mu.Unlock()
	if !active.open {
		return nil
	}
	return active
}

// List lists kind as the store does; inside a tick, a snapshot kind is read from the store once and answered from
// that read until the tick ends or a write through this store changes the kind.
func (s *SnapshotStore) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	var active *snapshot
	if snapshotKinds[kind] {
		active = current(ctx)
	}
	if active == nil {
		return s.store.List(ctx, kind, projectID)
	}
	key := listKey(kind, projectID)
	active.mu.Lock()
	cached, ok := active.lists[key]
	active.mu.Unlock()
	if ok {
		return copyList(cached), nil
	}
	values, err := s.store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	active.mu.Lock()
	if active.open {
		active.lists[key] = copyList(values)
	}
	active.mu.Unlock()
	return values, nil
}

// forget makes the tick read kind again: a write changed what it lists.
func forget(ctx context.Context, kind store.Kind) {
	active, _ := ctx.Value(snapshotKey{}).(*snapshot)
	if active == nil {
		return
	}
	prefix := string(kind) + "\x00"
	active.mu.Lock()
	defer active.mu.Unlock()
	for key := range active.lists {
		if strings.HasPrefix(key, prefix) {
			delete(active.lists, key)
		}
	}
}

// Put writes as the store does. The tick reads the written kind again afterwards, whether the write succeeded
// or not: a write that fails may have left nothing, but the next read must see whatever it did.
func (s *SnapshotStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	forget(ctx, kind)
	defer forget(ctx, kind)
	return s.store.Put(ctx, kind, value, expected)
}

// Atomic runs operation in a transaction of the store; its reads always read the store, so conditional writes
// keep checking the current revisions.
func (s *SnapshotStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	return s.store.Atomic(ctx, func(ctx context.Context) error {
		return operation(context.WithValue(ctx, transactionKey{}, true))
	})
}

// Reading runs work, a dispatcher tick, on a snapshot of the store's lists: each list work reads through ctx is
// read from the store once and answered from that read until work returns or a write through this store changes
// that kind.
func (s *SnapshotStore) Reading(ctx context.Context, work func(ctx context.Context) error) error {
	active := &snapshot{open: true, lists: map[string][]json.RawMessage{}}
	defer func() {
		active.mu.Lock()
		active.open = false
		active.lists = map[string][]json.RawMessage{}
		active.mu.Unlock()
	}()
	ctx = context.WithValue(context.WithValue(ctx, snapshotKey{}, active), transactionKey{}, false)
	return work(ctx)
}
