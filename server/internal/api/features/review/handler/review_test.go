package reviewhandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recorded is what the TypeScript review evidence services wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-review.json).
var recorded = func() *jsjson.Object {
	raw, err := os.ReadFile("testdata/typescript-review.json")
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
}()

var pool = items(member(recorded, "pool"))

func text(value any, path ...string) string {
	s, _ := member(value, path...).(string)
	return s
}

func asJSON(value any) string { return string(jsjson.MustStringify(value)) }

func now() float64 { n, _ := recorded.Number("now"); return n }

func codeOf(err error) any {
	if err == nil {
		return nil
	}
	var public *domain.Error
	if errors.As(err, &public) {
		return string(public.Code)
	}
	return err.Error()
}

// as decodes a recorded JSON value into a contract value.
func as[T any](t *testing.T, value any) *T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// world is a canonical store of the test's own holding exactly the records of a recorded state, each revision
// put in turn as the TypeScript generator put them into its fresh store, and a context over it with the
// generator's clock.
type world struct {
	store *store.Store
	ctx   *platform.Context
}

func newWorld(t *testing.T, state any) *world {
	t.Helper()
	database := apitest.NewDatabase(t)
	// The recorded state is written and observed as the database holds it; the services work through the
	// installation's store, which keeps the record contract.
	s := database.Recorded()
	history := map[string]bool{}
	for _, kind := range items(member(recorded, "history")) {
		history[kind.(string)] = true
	}
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		object := state.(*jsjson.Object)
		for _, kind := range object.Keys() {
			for _, entity := range items(member(object, kind)) {
				revisions := items(entity)
				if len(revisions) > 1 || history[kind] {
					for expected, at := range revisions {
						if _, err := s.Put(ctx, store.Kind(kind), jsjson.MustStringify(pool[int(at.(float64))]), int64(expected)); err != nil {
							return err
						}
					}
					continue
				}
				value := pool[int(revisions[0].(float64))]
				revision, _ := value.(*jsjson.Object).Number("revision")
				for expected := int64(0); expected < int64(revision); expected++ {
					if _, err := s.Put(ctx, store.Kind(kind), jsjson.MustStringify(value), expected); err != nil {
						return err
					}
				}
			}
		}
		return s.SaveSecret(ctx, text(recorded, "projectId"), text(recorded, "credential", "id"),
			store.Credential{Token: text(recorded, "credential", "token")})
	})
	if err != nil {
		t.Fatal(err)
	}
	c, err := platform.NewContext(platform.Dependencies{Store: database.Store(), Now: func() int64 { return int64(now()) }})
	if err != nil {
		t.Fatal(err)
	}
	return &world{store: s, ctx: c}
}

// kinds are the record kinds the recorded states hold.
var kinds = []store.Kind{"users", "memberships", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "feedback", "reviews", "evolutions"}

// current are the store's records by kind and id, each as its JSON.
func (w *world) current(t *testing.T) map[string]map[string]string {
	t.Helper()
	all := map[string]map[string]string{}
	for _, kind := range kinds {
		raws, err := w.store.List(t.Context(), kind, nil)
		if err != nil {
			t.Fatal(err)
		}
		for _, raw := range raws {
			object, err := record(raw)
			if err != nil {
				t.Fatal(err)
			}
			if all[string(kind)] == nil {
				all[string(kind)] = map[string]string{}
			}
			all[string(kind)][text(object, "id")] = asJSON(object)
		}
	}
	return all
}

// recordedCurrent are a recorded after-state's records by kind and id.
func recordedCurrent(state any) map[string]map[string]string {
	all := map[string]map[string]string{}
	object := state.(*jsjson.Object)
	for _, kind := range object.Keys() {
		all[kind] = map[string]string{}
		for _, at := range items(member(object, kind)) {
			value := pool[int(at.(float64))]
			all[kind][text(value, "id")] = asJSON(value)
		}
	}
	return all
}

func compareRecords(t *testing.T, got, want map[string]map[string]string) {
	t.Helper()
	for _, kind := range kinds {
		for id, value := range want[string(kind)] {
			if got[string(kind)][id] != value {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got[string(kind)][id], value)
			}
		}
		for id := range got[string(kind)] {
			if _, ok := want[string(kind)][id]; !ok {
				t.Errorf("%s %s was written, the TypeScript wrote none", kind, id)
			}
		}
	}
}

// tests/evolution-review.test.ts, tests/business-feedback-loop.test.ts: the terminal sessions and processing
// iterations become reviews with frozen inputs, code, checks and signals; repeated scans with unchanged
// inputs write nothing; feedback, pull request comments and ended pull requests are attached as observations;
// a queued review whose run ended is incomplete; only a source receipt's revision moving keeps a completed
// review; an adopted evolution records what a later change under it showed.
func TestSyncReviewTargets(t *testing.T) {
	for _, item := range items(member(recorded, "syncs")) {
		t.Run(text(item, "name"), func(t *testing.T) {
			t.Parallel()
			w := newWorld(t, member(item, "before"))
			var projectID *string
			if id, ok := member(item, "projectId").(string); ok {
				projectID = &id
			}
			if err := SyncReviewTargets(t.Context(), w.ctx, projectID); err != nil {
				t.Fatal(err)
			}
			after := w.current(t)
			compareRecords(t, after, recordedCurrent(member(item, "after")))
			if err := SyncReviewTargets(t.Context(), w.ctx, projectID); err != nil {
				t.Fatal(err)
			}
			again := w.current(t)
			if stable := asJSON(member(item, "stable")); stable != "true" {
				t.Fatalf("the TypeScript scan was not stable: %s", stable)
			}
			compareRecords(t, again, after)
		})
	}
}

// A scan with nothing to change writes nothing, so it never holds a write transaction (the TypeScript test
// spies on the store's transactions; here no record's revision moves).
func TestSyncWithoutChangesWritesNothing(t *testing.T) {
	for _, item := range items(member(recorded, "syncs")) {
		if text(item, "name") != "unchanged" {
			continue
		}
		w := newWorld(t, member(item, "before"))
		before := w.current(t)
		if err := SyncReviewTargets(t.Context(), w.ctx, nil); err != nil {
			t.Fatal(err)
		}
		compareRecords(t, w.current(t), before)
		return
	}
	t.Fatal("no unchanged case")
}

func TestSyncRefusesWithoutControl(t *testing.T) {
	s := apitest.NewDatabase(t).Store()
	refused := domain.NewError(domain.NotReady)
	c, err := platform.NewContext(platform.Dependencies{Store: s, ControlGuard: func(context.Context) error { return refused }})
	if err != nil {
		t.Fatal(err)
	}
	if err := SyncReviewTargets(t.Context(), c, nil); !errors.Is(err, refused) {
		t.Fatalf("got %v", err)
	}
}

// Permission and stop rules are checked before any source read or model dispatch: only the request's owners
// review its work and only administrators the project's, cancelled requests and stopped sessions are refused,
// and a review uses the allowance it shares.
func TestAssertReviewAdmission(t *testing.T) {
	for _, item := range items(member(recorded, "admissions")) {
		t.Run(text(item, "name"), func(t *testing.T) {
			t.Parallel()
			w := newWorld(t, member(item, "state"))
			review := as[cstore.Review](t, member(item, "review"))
			err := AssertReviewAdmission(t.Context(), w.ctx, text(item, "actorId"), review)
			if asJSON(codeOf(err)) != asJSON(member(item, "failure")) {
				t.Fatalf("got %v, want %s", err, asJSON(member(item, "failure")))
			}
		})
	}
}

// Proposal references bind content as well as revision.
func TestExactTarget(t *testing.T) {
	w := newWorld(t, member(recorded, "targetState"))
	for _, item := range items(member(recorded, "targets")) {
		t.Run(text(item, "name"), func(t *testing.T) {
			ref := as[cstore.EvolutionTarget](t, member(item, "ref"))
			got, err := ExactTarget(t.Context(), w.ctx, text(item, "projectId"), *ref)
			if asJSON(codeOf(err)) != asJSON(member(item, "failure")) {
				t.Fatalf("got %v, want %s", err, asJSON(member(item, "failure")))
			}
			var value any
			if got != nil {
				value = got
			}
			if asJSON(value) != asJSON(member(item, "record")) {
				t.Errorf("%s\nwant\n%s", asJSON(value), asJSON(member(item, "record")))
			}
		})
	}
}

// Separate adoption entry points cannot activate one member of a pending coordinated change.
func TestAssertIndependentAdoption(t *testing.T) {
	for _, item := range items(member(recorded, "adoptions")) {
		t.Run(text(item, "name"), func(t *testing.T) {
			w := newWorld(t, member(item, "state"))
			err := profilehandler.AssertIndependentAdoption(t.Context(), w.ctx, text(recorded, "projectId"), text(item, "id"))
			if asJSON(codeOf(err)) != asJSON(member(item, "failure")) {
				t.Fatalf("got %v, want %s", err, asJSON(member(item, "failure")))
			}
		})
	}
}

func TestIterationID(t *testing.T) {
	for _, item := range items(member(recorded, "iterations")) {
		run := member(item, "run").(*jsjson.Object)
		if got := IterationID(run); asJSON(got) != asJSON(member(item, "iterationId")) {
			t.Errorf("%s: %s", text(run, "id"), got)
		}
		if recordedID, ok := member(item, "recorded").(string); ok && recordedID != IterationID(run) {
			t.Errorf("%s: the run records %s", text(run, "id"), recordedID)
		}
	}
	for _, item := range items(member(recorded, "variants")) {
		if got := IterationID(member(item, "run").(*jsjson.Object)); got != text(item, "iterationId") {
			t.Errorf("variant: %s", got)
		}
	}
}

func TestTerminalForReview(t *testing.T) {
	for _, item := range items(member(recorded, "terminal")) {
		if got := TerminalForReview(cstore.RunStatus(text(item, "status"))); got != member(item, "terminal") {
			t.Errorf("%s: %v", text(item, "status"), got)
		}
	}
}

// A repeated receipt may advance storage metadata without creating new review evidence.
func TestReviewEvidenceDigest(t *testing.T) {
	for _, item := range items(member(recorded, "digests")) {
		evidence := member(item, "evidence").(*jsjson.Object)
		before := asJSON(evidence)
		if got := ReviewEvidenceDigest(evidence); got != text(item, "digest") || got != text(item, "recorded") {
			t.Errorf("%s, want %s", got, text(item, "digest"))
		}
		if asJSON(evidence) != before {
			t.Error("the evidence changed")
		}
		changed := evidence.Clone()
		sessions := slices.Clone(items(member(evidence, "sessions")))
		for i, session := range sessions {
			sessions[i] = session.(*jsjson.Object).Clone().Set("revision", 999.0)
		}
		changed.Set("sessions", sessions)
		if ReviewEvidenceDigest(changed) != text(item, "digest") {
			t.Error("a session revision changed the digest")
		}
	}
}

// tests/review-mode-switch.test.ts: a lost tier write is read back until it is settled, and a settled one is
// not read again.
func TestUnsettledTierWrite(t *testing.T) {
	for _, item := range items(member(recorded, "tierWrites")) {
		operation := as[cstore.Operation](t, member(item, "operation"))
		if got := UnsettledTierWrite(operation, now()); got != member(item, "unsettled") {
			t.Errorf("%s: %v", operation.ID, got)
		}
	}
}

func TestUnclearMerge(t *testing.T) {
	operations := map[string]*cstore.Operation{}
	for _, item := range items(member(recorded, "tierWrites")) {
		operation := as[cstore.Operation](t, member(item, "operation"))
		operations[operation.ID] = operation
	}
	for _, item := range items(member(recorded, "merges")) {
		var head *string
		if value, ok := member(item, "head").(string); ok {
			head = &value
		}
		operation := operations[text(item, "operation")]
		if got := UnclearMerge(operation, text(item, "pullId"), head); got != member(item, "unclear") {
			t.Errorf("%s with %v: %v", operation.ID, asJSON(member(item, "head")), got)
		}
	}
}

func TestMergeStopped(t *testing.T) {
	want := member(recorded, "mergeStopped").(*jsjson.Object)
	if len(MergeStopped) != want.Len() {
		t.Fatalf("%d stops, want %d", len(MergeStopped), want.Len())
	}
	for _, stop := range want.Keys() {
		if MergeStopped[deliveryhandler.PullWorkStop(stop)] != text(want, stop) {
			t.Errorf("%s: %q", stop, MergeStopped[deliveryhandler.PullWorkStop(stop)])
		}
	}
}
