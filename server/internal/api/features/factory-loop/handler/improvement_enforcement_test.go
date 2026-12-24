package factoryloophandler_test

import (
	"context"
	"slices"
	"strings"
	"testing"

	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recurredState is the state the last recorded call left in the TypeScript test in which an activated batch's guidance point
// recurred in two different requests after its activation, and the batch run.
func recurredState(t *testing.T) (*replaytest.World, string, *jsjson.Object) {
	t.Helper()
	f := loopFixtureOf(t)
	var last *replaytest.Case
	for i := range f.Cases {
		if strings.Contains(f.Cases[i].Test, "proposes the replaced profile once a cause recurs in two different requests") {
			last = &f.Cases[i]
		}
	}
	if last == nil {
		t.Fatal("no recorded recurrence")
	}
	// The records its last call left: the reviews of work under the activated definition included.
	after := *last
	after.Before = last.After
	w := replaytest.Start(t, f.Fixture, after, nil, withDecisionBasis)
	for _, text := range w.Records(t)["runs"] {
		run := replaytest.Object(t, []byte(text))
		if run.Has("improvement") {
			projectID, _ := run.String("projectId")
			return w, projectID, run
		}
	}
	t.Fatal("the recorded state has no batch")
	return nil, "", nil
}

// withPoints stores the batch run with each of its points changed by edit.
func withPoints(t *testing.T, w *replaytest.World, run *jsjson.Object, edit func(point *jsjson.Object)) {
	t.Helper()
	next := run.Clone()
	improvement, _ := next.Object("improvement")
	improvement = improvement.Clone()
	points, _ := improvement.Get("points")
	edited := []any{}
	for _, item := range points.([]any) {
		point := item.(*jsjson.Object).Clone()
		edit(point)
		edited = append(edited, point)
	}
	next.Set("improvement", improvement.Set("points", edited))
	revision, _ := run.Number("revision")
	put(t, w, "runs", next, int64(revision))
}

// put stores the record over the revision expected, in a transaction of its own.
func put(t *testing.T, w *replaytest.World, kind store.Kind, record *jsjson.Object, expected int64) {
	t.Helper()
	if err := w.Store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.Store.Put(ctx, kind, jsjson.MustStringify(record), expected)
		return err
	}); err != nil {
		t.Fatal(err)
	}
}

// recurAgain stores a copy of the completed review of work under the activated definition that found the batch's
// cause, as the review of another request's work.
func recurAgain(t *testing.T, w *replaytest.World, requestID string) {
	t.Helper()
	for _, text := range w.Records(t)["reviews"] {
		review := replaytest.Object(t, []byte(text))
		if kind, _ := review.String("kind"); kind != "session" || !strings.Contains(text, `"cause":"instruction_ignored"`) ||
			!strings.Contains(text, `"status":"completed"`) {
			continue
		}
		var decoded cstore.Review
		if err := cstore.Decode("reviews", []byte(text), &decoded); err != nil {
			t.Fatal(err)
		}
		if decoded.Assessment == nil || len(decoded.Evidence.Sessions) == 0 || decoded.Evidence.Sessions[0].Profile.ID != activatedProfileID(t, w) {
			continue
		}
		copy := review.Clone().Set("id", "recurred-"+requestID).Set("requestId", requestID).Set("revision", 1.0)
		put(t, w, "reviews", copy, 0)
		return
	}
	t.Fatal("no review of work under the activated definition")
}

// activatedProfileID is the profile the adopted bundle activated.
func activatedProfileID(t *testing.T, w *replaytest.World) string {
	t.Helper()
	for _, text := range w.Records(t)["evolutions"] {
		var evolution cstore.Evolution
		if err := cstore.Decode("evolutions", []byte(text), &evolution); err != nil {
			t.Fatal(err)
		}
		for _, target := range evolution.Targets {
			if evolution.Status == cstore.EvolutionStatusAdopted && target.Kind == cstore.EvolutionTargetKindProfile {
				return target.ID
			}
		}
	}
	t.Fatal("no adopted bundle")
	return ""
}

// A cause an activated batch fixed only by guidance needs a check in the next pattern review once it recurred in
// two different logical requests of work under the activated definition, not after one; one the batch enforced by a
// check does not, and a point recorded before points had a kind reads as its proposal plans.
func TestACauseAGuidanceFixDidNotStopNeedsACheck(t *testing.T) {
	t.Parallel()
	w, projectID, _ := recurredState(t)
	required := func() []cstore.Cause {
		t.Helper()
		causes, err := factoryloophandler.CheckRequiredCauses(t.Context(), w.Ctx, projectID)
		if err != nil {
			t.Fatal(err)
		}
		return causes
	}
	// The recorded state holds one recurrence: one request is no reason.
	if causes := required(); len(causes) != 0 {
		t.Fatalf("causes %v after one recurrence, want none", causes)
	}
	// A request of another logical key whose work under the definition no review found the cause in yet.
	var other string
	recurred := reviewRequests(t, w)
	for id := range w.Records(t)["requests"] {
		if !slices.Contains(recurred, id) {
			other = id
		}
	}
	if other == "" {
		t.Fatal("no request without a recurrence")
	}
	recurAgain(t, w, other)
	if causes := required(); !slices.Equal(causes, []cstore.Cause{cstore.InstructionIgnored}) {
		t.Fatalf("causes %v, want the recurred guidance point's cause", causes)
	}

	// The previous release's record: no kind, a proposal without a registered check, so guidance.
	_, _, run := recurredStateRun(t, w)
	withPoints(t, w, run, func(point *jsjson.Object) { point.Delete("enforcement") })
	if causes := required(); !slices.Equal(causes, []cstore.Cause{cstore.InstructionIgnored}) {
		t.Fatalf("causes %v, want the cause of a point recorded without a kind", causes)
	}

	_, _, run = recurredStateRun(t, w)
	withPoints(t, w, run, func(point *jsjson.Object) { point.Set("enforcement", "registered") })
	if causes := required(); len(causes) != 0 {
		t.Fatalf("causes %v, want none once a check enforced the point", causes)
	}
}

// reviewRequests are the requests whose work a review under the activated definition found the cause in.
func reviewRequests(t *testing.T, w *replaytest.World) []string {
	t.Helper()
	profile := activatedProfileID(t, w)
	var out []string
	for _, text := range w.Records(t)["reviews"] {
		var review cstore.Review
		if err := cstore.Decode("reviews", []byte(text), &review); err != nil {
			t.Fatal(err)
		}
		if review.Assessment == nil || review.RequestID == nil {
			continue
		}
		if slices.ContainsFunc(review.Evidence.Sessions, func(session cstore.ReviewSession) bool { return session.Profile.ID == profile }) {
			out = append(out, *review.RequestID)
		}
	}
	return out
}

// recurredStateRun is the batch run as the store holds it now.
func recurredStateRun(t *testing.T, w *replaytest.World) (string, string, *jsjson.Object) {
	t.Helper()
	for id, text := range w.Records(t)["runs"] {
		run := replaytest.Object(t, []byte(text))
		if run.Has("improvement") {
			projectID, _ := run.String("projectId")
			return id, projectID, run
		}
	}
	t.Fatal("no batch")
	return "", "", nil
}
