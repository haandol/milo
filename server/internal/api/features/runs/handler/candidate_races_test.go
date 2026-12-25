package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// interceptedStore is a state store whose writes first pass through before (nil: none), which may fail them or
// write through another connection first.
type interceptedStore struct {
	platform.StateStore
	mu     sync.Mutex
	before func(ctx context.Context, kind store.Kind) error
}

func (s *interceptedStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	s.mu.Lock()
	before := s.before
	s.mu.Unlock()
	if before != nil {
		if err := before(ctx, kind); err != nil {
			return nil, err
		}
	}
	return s.StateStore.Put(ctx, kind, value, expected)
}

// assertRecords fails unless the store holds exactly the recorded set and no audit entry.
func assertRecords(t *testing.T, r *candidateReplay, want map[string]map[string]string) {
	t.Helper()
	got := r.records(t)
	for _, kind := range candidateKinds {
		ids := map[string]bool{}
		for id := range got[kind] {
			ids[id] = true
		}
		for id := range want[kind] {
			ids[id] = true
		}
		sorted := make([]string, 0, len(ids))
		for id := range ids {
			sorted = append(sorted, id)
		}
		sort.Strings(sorted)
		for _, id := range sorted {
			if got[kind][id] != want[kind][id] {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got[kind][id], want[kind][id])
			}
		}
	}
	for id := range got["projects"] {
		entries, err := r.store.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		if len(entries) > 0 {
			t.Errorf("audited %+v", entries)
		}
	}
}

// errConnectionLost is a write that never reached the store, as a server stopping mid-transaction leaves it.
var errConnectionLost = errors.New("the connection to the store was lost")

// An acceptance is one transaction: when its run's write fails — the server stopped after the baseline,
// ontology, analysis, decision, ticket review, screen or request writes of the same acceptance — nothing of it
// is written and nothing is audited. A restarted server, with a new store connection and service, then accepts
// the same result as the TypeScript service did, byte for byte. Every successful recorded call.
func TestAnInterruptedAcceptanceWritesNothingAndARestartedServerAcceptsIt(t *testing.T) {
	for i, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		if at(item, "failure") != nil {
			continue
		}
		t.Run(fmt.Sprintf("%s#%d %s", text(item, "test"), i, text(item, "call")), func(t *testing.T) {
			t.Parallel()
			if kind := outsideContract(item); kind != "" {
				t.Skipf("the TypeScript test stored a %s record outside the contract", kind)
			}
			r := newCandidateReplay(t, item, nil)
			intercepted := &interceptedStore{StateStore: r.store, before: func(_ context.Context, kind store.Kind) error {
				if kind == "runs" {
					return errConnectionLost
				}
				return nil
			}}
			r.ctx, r.results = replayServer(t, item, intercepted)
			if err := r.call(t, item); !errors.Is(err, errConnectionLost) {
				t.Fatalf("got %v, want the lost write", err)
			}
			assertRecords(t, r, byKindAndID(recordedState(at(item, "before"))))
			r.store = r.db.Store()
			r.ctx, r.results = replayServer(t, item, r.store)
			if err := r.call(t, item); err != nil {
				t.Fatalf("the restarted server failed: %v", err)
			}
			compareCandidateRecords(t, r, item)
		})
	}
}

// analysisAcceptance is a recorded acceptance of a request's analysis that completed.
func analysisAcceptance(t *testing.T) *jsjson.Object {
	t.Helper()
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		if text(item, "call") == "accept" && text(item, "args", "candidate", "kind") == "analysis" && at(item, "failure") == nil {
			return item
		}
	}
	t.Fatal("no recorded analysis acceptance")
	return nil
}

// stopEdits are the stops another server may write beside an analysis acceptance: the run's cancellation and
// the request's.
var stopEdits = []struct {
	name string
	kind store.Kind
	id   func(item *jsjson.Object) string
	edit func(record *jsjson.Object, now float64)
}{
	{"the run's cancellation", "runs", func(item *jsjson.Object) string { return text(item, "args", "id") },
		func(record *jsjson.Object, now float64) {
			record.Set("cancelRequested", true).Set("cancelRequestedAt", now)
		}},
	{"the request's cancellation", "requests", func(item *jsjson.Object) string {
		run, _ := jsjson.Parse(byKindAndID(recordedState(at(item, "before")))["runs"][text(item, "args", "id")])
		return text(run, "requestId")
	}, func(record *jsjson.Object, _ float64) { record.Set("state", "cancelled") }},
}

// writeStop writes a stop through another server's store, in a transaction of its own, and answers the record
// as stored. between (nil: none) runs in each attempt after the record is read.
func writeStop(other *store.Store, kind store.Kind, id string, edit func(*jsjson.Object, float64), now float64, between func()) (string, error) {
	var stored json.RawMessage
	err := other.Atomic(context.Background(), func(ctx context.Context) error {
		raw, err := other.Get(ctx, kind, id)
		if err != nil {
			return err
		}
		if between != nil {
			between()
		}
		value, _ := jsjson.ParseBytes(raw)
		record := value.(*jsjson.Object)
		revision, _ := record.Number("revision")
		edit(record, now)
		stored, err = other.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	})
	return string(stored), err
}

// The TypeScript candidate analysis: a run whose cancellation was requested, or a request cancelled, before its
// analysis is accepted refuses the analysis with cancelled; the request keeps its state and nothing but the stop is
// written.
func TestAStopBeforeTheAnalysisIsAcceptedRefusesIt(t *testing.T) {
	item := analysisAcceptance(t)
	now, _ := item.Number("now")
	for _, stop := range stopEdits {
		t.Run(stop.name, func(t *testing.T) {
			r := newCandidateReplay(t, item, nil)
			stopped, err := writeStop(r.db.Store(), stop.kind, stop.id(item), stop.edit, now, nil)
			if err != nil {
				t.Fatal(err)
			}
			if err := r.call(t, item); codeOf(err) != domain.Cancelled {
				t.Fatalf("got %v, want cancelled", err)
			}
			want := byKindAndID(recordedState(at(item, "before")))
			want[string(stop.kind)][stop.id(item)] = stopped
			assertRecords(t, r, want)
		})
	}
}

// A stop another server commits while an analysis is being accepted is serialized with the acceptance, never
// interleaved: the acceptance's writes are refused as a whole, it is tried again on the stopped record, and it
// refuses the analysis as if the stop had come before it.
func TestAStopCommittedWhileTheAnalysisIsAcceptedRefusesIt(t *testing.T) {
	item := analysisAcceptance(t)
	now, _ := item.Number("now")
	for _, stop := range stopEdits {
		t.Run(stop.name, func(t *testing.T) {
			r := newCandidateReplay(t, item, nil)
			other := r.db.Store()
			var once sync.Once
			var stopped string
			var failed error
			intercepted := &interceptedStore{StateStore: r.store, before: func(context.Context, store.Kind) error {
				once.Do(func() { stopped, failed = writeStop(other, stop.kind, stop.id(item), stop.edit, now, nil) })
				return nil
			}}
			r.ctx, r.results = replayServer(t, item, intercepted)
			err := r.call(t, item)
			if failed != nil {
				t.Fatalf("the stop failed: %v", failed)
			}
			if codeOf(err) != domain.Cancelled {
				t.Fatalf("got %v, want cancelled", err)
			}
			want := byKindAndID(recordedState(at(item, "before")))
			want[string(stop.kind)][stop.id(item)] = stopped
			assertRecords(t, r, want)
		})
	}
}

// An analysis accepted while another server is writing a stop is serialized with the stop, never interleaved: the
// acceptance records the analysis as the TypeScript service did, and the stop's transaction is tried again on what
// it wrote and lands on top of it.
func TestAStopWrittenWhileTheAnalysisIsAcceptedFollowsIt(t *testing.T) {
	item := analysisAcceptance(t)
	now, _ := item.Number("now")
	for _, stop := range stopEdits {
		t.Run(stop.name, func(t *testing.T) {
			r := newCandidateReplay(t, item, nil)
			var once sync.Once
			var accepting error
			stopped, err := writeStop(r.db.Store(), stop.kind, stop.id(item), stop.edit, now, func() {
				once.Do(func() { accepting = r.call(t, item) })
			})
			if accepting != nil {
				t.Fatalf("the acceptance failed: %v", accepting)
			}
			if err != nil {
				t.Fatalf("the stop failed: %v", err)
			}
			after := byKindAndID(recordedState(at(item, "after")))
			accepted, _ := jsjson.Parse(after[string(stop.kind)][stop.id(item)])
			record := accepted.(*jsjson.Object)
			revision, _ := record.Number("revision")
			stop.edit(record, now)
			if want := asJSON(record.Set("revision", revision+1)); stopped != want {
				t.Fatalf("the stop wrote\n%s\nwant\n%s", stopped, want)
			}
			after[string(stop.kind)][stop.id(item)] = stopped
			got := r.records(t)
			for _, kind := range candidateKinds {
				for id, body := range after[kind] {
					if got[kind][id] != body {
						t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got[kind][id], body)
					}
				}
				if len(got[kind]) != len(after[kind]) {
					t.Errorf("%s: %d records, want %d", kind, len(got[kind]), len(after[kind]))
				}
			}
		})
	}
}
