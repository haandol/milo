package platform

import (
	"context"
	"encoding/json"
	"errors"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// memory is a canonical store that counts its list reads.
type memory struct {
	documents map[store.Kind][]json.RawMessage
	reads     map[store.Kind]int
	putErr    error
}

func newMemory() *memory {
	return &memory{
		documents: map[store.Kind][]json.RawMessage{
			"runs":              {json.RawMessage(`{"id":"run-1","projectId":"p"}`)},
			"runtimeExecutions": {json.RawMessage(`{"id":"work-1","projectId":"p"}`)},
			"requests":          {json.RawMessage(`{"id":"request-1","projectId":"p"}`)},
		},
		reads: map[store.Kind]int{},
	}
}

func (m *memory) List(_ context.Context, kind store.Kind, _ *string) ([]json.RawMessage, error) {
	m.reads[kind]++
	return copyList(m.documents[kind]), nil
}

func (m *memory) Put(_ context.Context, kind store.Kind, value json.RawMessage, _ int64) (json.RawMessage, error) {
	if m.putErr != nil {
		return nil, m.putErr
	}
	m.documents[kind] = append(m.documents[kind], value)
	return value, nil
}

func (m *memory) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	return operation(ctx)
}

func listed(t *testing.T, s *SnapshotStore, ctx context.Context, kind store.Kind) int {
	t.Helper()
	values, err := s.List(ctx, kind, nil)
	if err != nil {
		t.Fatal(err)
	}
	return len(values)
}

func TestATickReadsEachWorkListOnce(t *testing.T) {
	base := newMemory()
	s := NewSnapshotStore(base)
	err := s.Reading(context.Background(), func(ctx context.Context) error {
		for i := 0; i < 3; i++ {
			listed(t, s, ctx, "runs")
			listed(t, s, ctx, "runtimeExecutions")
		}
		project := "p"
		if _, err := s.List(ctx, "runs", &project); err != nil {
			return err
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	// The work list is read once per scope; runtime executions, which the runner writes elsewhere, every time.
	if base.reads["runs"] != 2 || base.reads["runtimeExecutions"] != 3 {
		t.Fatalf("reads = %v", base.reads)
	}
	// Outside a tick every list reads the store.
	listed(t, s, context.Background(), "runs")
	listed(t, s, context.Background(), "runs")
	if base.reads["runs"] != 4 {
		t.Fatalf("reads outside a tick = %d", base.reads["runs"])
	}
}

func TestAWriteThroughTheStoreMakesTheTickReadItsKindAgain(t *testing.T) {
	for _, failing := range []bool{false, true} {
		base := newMemory()
		if failing {
			base.putErr = domain.NewError(domain.Conflict)
		}
		s := NewSnapshotStore(base)
		_ = s.Reading(context.Background(), func(ctx context.Context) error {
			listed(t, s, ctx, "runs")
			listed(t, s, ctx, "requests")
			_, err := s.Put(ctx, "runs", json.RawMessage(`{"id":"run-2","projectId":"p"}`), 0)
			if failing != (err != nil) {
				t.Fatalf("put = %v", err)
			}
			want := 2
			if failing {
				want = 1
			}
			if got := listed(t, s, ctx, "runs"); got != want {
				t.Fatalf("runs after the write = %d, want %d", got, want)
			}
			listed(t, s, ctx, "requests")
			return nil
		})
		// A write, even a failed one, forgets its own kind only.
		if base.reads["runs"] != 2 || base.reads["requests"] != 1 {
			t.Fatalf("failing=%v reads = %v", failing, base.reads)
		}
	}
}

func TestReadsInsideATransactionAlwaysReadTheStore(t *testing.T) {
	base := newMemory()
	s := NewSnapshotStore(base)
	_ = s.Reading(context.Background(), func(ctx context.Context) error {
		listed(t, s, ctx, "runs")
		return s.Atomic(ctx, func(ctx context.Context) error {
			listed(t, s, ctx, "runs")
			listed(t, s, ctx, "runs")
			// A write inside the transaction still makes the tick read the kind again.
			_, err := s.Put(ctx, "runs", json.RawMessage(`{"id":"run-2","projectId":"p"}`), 0)
			return err
		})
	})
	if base.reads["runs"] != 3 {
		t.Fatalf("reads = %d, want 3", base.reads["runs"])
	}
	_ = s.Reading(context.Background(), func(ctx context.Context) error {
		_ = s.Atomic(ctx, func(ctx context.Context) error { listed(t, s, ctx, "runs"); return nil })
		// What a transaction read never fills the snapshot.
		listed(t, s, ctx, "runs")
		return nil
	})
	if base.reads["runs"] != 5 {
		t.Fatalf("reads = %d, want 5", base.reads["runs"])
	}
}

func TestASnapshotListIsACopy(t *testing.T) {
	s := NewSnapshotStore(newMemory())
	_ = s.Reading(context.Background(), func(ctx context.Context) error {
		first, _ := s.List(ctx, "runs", nil)
		first[0][2] = 'X'
		_ = append(first, json.RawMessage(`{}`))
		second, _ := s.List(ctx, "runs", nil)
		second[0][2] = 'Y'
		third, _ := s.List(ctx, "runs", nil)
		if len(third) != 1 || string(third[0]) != `{"id":"run-1","projectId":"p"}` {
			t.Fatalf("third = %s", third)
		}
		return nil
	})
}

func TestWorkThatOutlivesTheTickReadsTheStore(t *testing.T) {
	base := newMemory()
	s := NewSnapshotStore(base)
	var kept context.Context
	work := errors.New("work failed")
	if err := s.Reading(context.Background(), func(ctx context.Context) error {
		listed(t, s, ctx, "runs")
		kept = ctx
		return work
	}); !errors.Is(err, work) {
		t.Fatalf("Reading = %v, want the work's failure", err)
	}
	listed(t, s, kept, "runs")
	listed(t, s, kept, "runs")
	if base.reads["runs"] != 3 {
		t.Fatalf("reads = %d, want 3", base.reads["runs"])
	}
}
