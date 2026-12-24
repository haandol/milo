package factoryloophandler_test

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"testing"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// mergedRecompare is the recorded comparison again of a merged improvement request whose default branch holds
// a definition other than the compared one (the first attempt of the TypeScript test whose provider read ran
// past its limit), and its provider calls answering at once.
func mergedRecompare(t *testing.T, f *loopFixture) (replaytest.Case, []replaytest.SourceCall) {
	t.Helper()
	c := f.Find(t, "reads the merged definition past its time limit", "recompare", 0)
	calls := slices.Clone(c.Source)
	for i := range calls {
		calls[i].Now = c.Now
	}
	return c, calls
}

// comparisonState is what an attempt that records nothing must leave as it was: the request, its bundles'
// statuses, the comparisons and the replays.
type comparisonState struct {
	run        *jsjson.Object
	bundles    []string
	benchmarks []string
	replays    []string
}

func comparisonOf(t *testing.T, w *replaytest.World, runID string) comparisonState {
	t.Helper()
	records := w.Records(t)
	state := comparisonState{run: replaytest.Object(t, []byte(records["runs"][runID]))}
	for id, text := range records["evolutions"] {
		status, _ := replaytest.Object(t, []byte(text)).String("status")
		state.bundles = append(state.bundles, id+" "+status)
	}
	for _, text := range records["benchmarks"] {
		state.benchmarks = append(state.benchmarks, text)
	}
	for _, text := range records["runs"] {
		if replaytest.Object(t, []byte(text)).Has("benchmark") {
			state.replays = append(state.replays, text)
		}
	}
	for _, list := range [][]string{state.bundles, state.benchmarks, state.replays} {
		slices.Sort(list)
	}
	return state
}

func improvementOf(t *testing.T, run *jsjson.Object) *jsjson.Object {
	t.Helper()
	improvement, ok := run.Object("improvement")
	if !ok {
		t.Fatal("the request has no improvement")
	}
	return improvement
}

func expectUnchangedComparison(t *testing.T, before, after comparisonState) {
	t.Helper()
	if !slices.Equal(after.bundles, before.bundles) {
		t.Errorf("bundles %v, want %v", after.bundles, before.bundles)
	}
	if !slices.Equal(after.benchmarks, before.benchmarks) {
		t.Error("the comparisons changed")
	}
	if !slices.Equal(after.replays, before.replays) {
		t.Error("the replays changed")
	}
}

// endingSource is the provider with an end of the request landing while it reads the snapshot.
type endingSource struct {
	sourceport.Port
	end func(ctx context.Context)
}

func (s endingSource) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	if s.end != nil {
		s.end(ctx)
	}
	return s.Port.Snapshot(ctx, connection, credential, sha)
}

// An end that does not wait for the comparison, such as Milo's own, lands during the provider read of the
// merged definition: the comparison records no bundle and no comparison, lets its claim go, and the request
// keeps the end and its earlier comparison.
func TestAnEndDuringTheReadRecordsNoBundleOrComparison(t *testing.T) {
	f := loopFixtureOf(t)
	c, calls := mergedRecompare(t, f)
	w := replaytest.Start(t, f.Fixture, c, calls, withDecisionBasis)
	args := replaytest.Object(t, c.Args)
	runID, _ := args.String("runId")
	projectID, _ := args.String("projectId")
	actor, _ := args.Get("actor")
	before := comparisonOf(t, w, runID)
	ended := false
	w.Ctx.Source = endingSource{Port: w.Ctx.Source, end: func(ctx context.Context) {
		if ended {
			return
		}
		ended = true
		// The end is the store's own transaction, apart from the comparison's.
		err := w.Store.Atomic(context.Background(), func(ctx context.Context) error {
			raw, err := w.Store.Require(ctx, "runs", runID)
			if err != nil {
				return err
			}
			latest := replaytest.Object(t, raw)
			revision, _ := latest.Number("revision")
			improvement := improvementOf(t, latest).Clone().Set("ended", jsjson.Obj("reason", "Ended.", "actorId", nil, "at", w.Ctx.Now()))
			_, err = w.Store.Put(ctx, "runs", jsjson.MustStringify(latest.Clone().Set("improvement", improvement)), int64(revision))
			return err
		})
		if err != nil {
			t.Error(err)
		}
	}}
	h := &hooks{t: t, f: f, w: w}
	services := composed(w.Ctx, h, h, nil)
	_, _ = services.improvements.Recompare(t.Context(), replaytest.Actor(t, actor), projectID, runID, jsjson.NewObject())
	if !ended {
		t.Fatal("the end did not land during the read")
	}
	if len(h.errs) > 0 || h.next > 0 {
		t.Errorf("hook calls: %v", h.errs)
	}
	after := comparisonOf(t, w, runID)
	improvement := improvementOf(t, after.run)
	if reason, _ := improvementOf(t, after.run).Object("ended"); reason == nil || member(reason, "reason") != "Ended." {
		t.Errorf("ended = %v, want the end that landed", reason)
	}
	if improvement.Has("comparing") {
		t.Error("the claim was not let go")
	}
	if member(improvement, "benchmarkId") != member(improvementOf(t, before.run), "benchmarkId") {
		t.Error("the request names another comparison")
	}
	ids := func(items []string) []string {
		out := []string{}
		for _, item := range items {
			out = append(out, strings.Fields(item)[0])
		}
		return out
	}
	if !slices.Equal(ids(after.bundles), ids(before.bundles)) {
		t.Errorf("bundles %v, want %v", after.bundles, before.bundles)
	}
	if !slices.Equal(after.benchmarks, before.benchmarks) || !slices.Equal(after.replays, before.replays) {
		t.Error("a comparison or replay was recorded")
	}
}

func member(object *jsjson.Object, key string) any {
	value, _ := object.Get(key)
	return value
}

// clockingStore moves the clock by a step whenever a bundle is written while slow, as a store write that takes
// that long would.
type clockingStore struct {
	platform.StateStore
	slow   *bool
	offset *int64
}

func (s clockingStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	stored, err := s.StateStore.Put(ctx, kind, value, expected)
	if kind == "evolutions" && *s.slow {
		*s.offset += factoryloopdomain.ComparisonClaimMS
	}
	return stored, err
}

// A comparison whose record would end past its claim's lifetime is undone (not_ready): no bundle, comparison,
// replay or claim of it stays, and the request still names its earlier bundle and comparison. The next attempt,
// within its limits, compares the merged definition as if nothing had happened.
func TestARecordPastTheClaimLifetimeRecordsNothingAndTheNextAttemptCompares(t *testing.T) {
	f := loopFixtureOf(t)
	c, calls := mergedRecompare(t, f)
	w := replaytest.Start(t, f.Fixture, c, append(slices.Clone(calls), calls...), withDecisionBasis)
	args := replaytest.Object(t, c.Args)
	runID, _ := args.String("runId")
	projectID, _ := args.String("projectId")
	actor, _ := args.Get("actor")
	slow, offset := true, int64(0)
	w.Ctx.Store = clockingStore{StateStore: w.Ctx.Store, slow: &slow, offset: &offset}
	w.Ctx.Now = func() int64 { return w.Now() + offset }
	h := &hooks{t: t, f: f, w: w}
	services := composed(w.Ctx, h, h, nil)
	before := comparisonOf(t, w, runID)
	_, err := services.improvements.Recompare(t.Context(), replaytest.Actor(t, actor), projectID, runID, jsjson.NewObject())
	if code := replaytest.Code(err); code != "not_ready" {
		t.Fatalf("failure %v (%s), want not_ready", err, code)
	}
	late := comparisonOf(t, w, runID)
	improvement := improvementOf(t, late.run)
	if improvement.Has("comparing") {
		t.Error("the late attempt's claim stayed")
	}
	earlier := improvementOf(t, before.run)
	for _, key := range []string{"evolutionId", "benchmarkId"} {
		if member(improvement, key) != member(earlier, key) {
			t.Errorf("%s = %v, want %v", key, member(improvement, key), member(earlier, key))
		}
	}
	expectUnchangedComparison(t, before, late)
	slow = false
	if _, err := services.improvements.Recompare(t.Context(), replaytest.Actor(t, actor), projectID, runID, jsjson.NewObject()); err != nil {
		t.Fatal(err)
	}
	next := improvementOf(t, comparisonOf(t, w, runID).run)
	if next.Has("comparing") {
		t.Error("the next attempt's claim stayed")
	}
	if member(next, "benchmarkId") == member(earlier, "benchmarkId") {
		t.Error("the next attempt started no comparison")
	}
	bundleID, _ := next.String("evolutionId")
	raw, err := w.Store.Require(t.Context(), "evolutions", bundleID)
	if err != nil {
		t.Fatal(err)
	}
	if status, _ := replaytest.Object(t, raw).String("status"); status != "proposed" {
		t.Errorf("the new bundle is %s, want proposed", status)
	}
	if len(h.errs) > 0 {
		t.Errorf("hook calls: %v", h.errs)
	}
}

// failingStore fails the write of an adopted bundle, as a store whose last write of the activation fails.
type failingStore struct{ platform.StateStore }

var errInjected = errors.New("injected save failure")

func (s failingStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	if kind == "evolutions" && member(replaytestObject(value), "status") == "adopted" {
		return nil, errInjected
	}
	return s.StateStore.Put(ctx, kind, value, expected)
}

func replaytestObject(raw json.RawMessage) *jsjson.Object {
	value, _ := jsjson.ParseBytes(raw)
	object, _ := value.(*jsjson.Object)
	return object
}

// An activation whose final store write fails rolls back every member: the project, the candidate profile and
// the bundle stay exactly as they were, and nothing is audited.
func TestAFailedActivationChangesNothing(t *testing.T) {
	f := loopFixtureOf(t)
	c := f.Find(t, "does not reset consumed rounds", "activate", 0)
	if c.Failure != nil {
		t.Fatal("the recorded activation failed")
	}
	w := replaytest.Start(t, f.Fixture, c, c.Source, withDecisionBasis)
	w.Ctx.Store = failingStore{StateStore: w.Ctx.Store}
	args := replaytest.Object(t, c.Args)
	projectID, _ := args.String("projectId")
	id, _ := args.String("id")
	actor, _ := args.Get("actor")
	raw, _ := args.Get("raw")
	h := &hooks{t: t, f: f, w: w}
	services := composed(w.Ctx, h, h, nil)
	if _, err := services.evolutions.Activate(t.Context(), replaytest.Actor(t, actor), projectID, id, raw); !errors.Is(err, errInjected) {
		t.Fatalf("failure %v, want the injected one", err)
	}
	want := replaytest.StateRecords(t, f.Fixture, c.Before)
	got := w.Records(t)
	for _, kind := range replaytest.Kinds {
		for id, text := range want[kind] {
			if got[kind][id] != text {
				t.Errorf("%s %s changed:\n got %s\nwant %s", kind, id, got[kind][id], text)
			}
		}
		if len(got[kind]) != len(want[kind]) {
			t.Errorf("%s: %d records, want %d", kind, len(got[kind]), len(want[kind]))
		}
	}
	entries, err := w.Store.History(t.Context(), projectID, 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) > 0 {
		t.Errorf("audited %v", entries)
	}
}
