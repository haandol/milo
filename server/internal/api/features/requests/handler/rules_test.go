package requestshandler

import (
	"context"
	"slices"
	"sync"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fixtureCaseNamed is the fixture case with the name.
func fixtureCaseNamed(t *testing.T, name string) (*fixture, fixtureCase) {
	t.Helper()
	f := load(t)
	for _, c := range f.Cases {
		if c.Name == name {
			return f, c
		}
	}
	t.Fatalf("no fixture case %q", name)
	return nil, fixtureCase{}
}

// goAnswer runs a fixture case's call on the Go services against its records.
func goAnswer(t *testing.T, name string) any {
	t.Helper()
	f, c := fixtureCaseNamed(t, name)
	h := newHarness(t, f, c)
	var result any
	if err := h.store.Atomic(t.Context(), func(ctx context.Context) error {
		var err error
		result, err = h.call(ctx, c)
		return err
	}); err != nil {
		t.Fatalf("%s: %v", name, err)
	}
	return result
}

// tests/pull-work-stops.test.ts: counts the split plan in the basis of a decision-scoped analysis.
func TestSplitPlanCountsInTheBasis(t *testing.T) {
	if goAnswer(t, "basis: stored") == nil {
		t.Fatal("a decision-scoped analysis has no relevant basis")
	}
	if goAnswer(t, "project basis: split") == goAnswer(t, "project basis: stored") {
		t.Fatal("a split plan left the basis unchanged")
	}
}

// tests/context-decisions.test.ts: cannot treat newly unknown analysis coverage as unchanged meaning.
func TestUnknownCoverageChangesTheBasis(t *testing.T) {
	if goAnswer(t, "basis: unknown coverage") != nil {
		t.Fatal("an analysis with unknown coverage has a relevant basis")
	}
	if goAnswer(t, "project basis: unknown coverage") == goAnswer(t, "project basis: stored") {
		t.Fatal("unknown coverage left the basis unchanged")
	}
}

// tests/context-decisions.test.ts: preserves an unrelated approval across adoption of a changed disjoint context
// and invalidates a relevant change.
func TestOnlySelectedMeaningChangesTheBasis(t *testing.T) {
	adopted := goAnswer(t, "disjoint basis: adopted")
	if unrelated := goAnswer(t, "disjoint basis: unrelated change"); unrelated != adopted {
		t.Fatalf("a change of a context outside the scope moved the basis: %v, %v", unrelated, adopted)
	}
	if goAnswer(t, "disjoint basis: relevant change") == adopted {
		t.Fatal("a change of the selected meaning left the basis unchanged")
	}
}

func task(key string, dependsOn ...string) cstore.AnalysisSubtask {
	if dependsOn == nil {
		dependsOn = []string{}
	}
	return cstore.AnalysisSubtask{Key: key, Title: "Task " + key, Goal: "Do " + key, DependsOn: dependsOn}
}

// tests/decomposition.test.ts: orders a valid split by its dependencies.
func TestValidSplitOrdersByDependencies(t *testing.T) {
	split := ValidSplit([]cstore.AnalysisSubtask{task("b", "a"), task("a"), task("c", "b")})
	var keys []string
	for _, subtask := range split {
		keys = append(keys, subtask.Key)
	}
	if !slices.Equal(keys, []string{"a", "b", "c"}) {
		t.Fatalf("order = %v", keys)
	}
}

// tests/decomposition.test.ts: discards an unusable split.
func TestValidSplitDiscards(t *testing.T) {
	many := make([]cstore.AnalysisSubtask, 9)
	for i := range many {
		many[i] = task("t" + jsjson.FormatNumber(float64(i)))
	}
	for name, subtasks := range map[string][]cstore.AnalysisSubtask{
		"a cycle":                  {task("a", "b"), task("b", "a")},
		"a self dependency":        {task("a", "a"), task("b")},
		"an unknown key":           {task("a", "z"), task("b")},
		"a duplicate key":          {task("a"), task("a")},
		"a single subtask":         {task("a")},
		"more than eight subtasks": many,
		"a repeated dependency":    {task("a"), task("b", "a", "a")},
		"no subtasks":              nil,
	} {
		if split := ValidSplit(subtasks); split != nil {
			t.Errorf("%s: kept %v", name, split)
		}
	}
}

// tests/decomposition.test.ts: treats a cancelled dependency as unfinished and keeps the dependent waiting; the
// cancelled subtask itself has ended for its parent.
func TestCancelledDependencyStaysUnfinished(t *testing.T) {
	parent := "parent"
	schema := &cstore.WorkRequest{ID: "schema", State: cstore.WorkRequestStateCancelled, ParentID: cstore.Of(parent),
		Origin: cstore.Of(cstore.Subtask)}
	api := &cstore.WorkRequest{ID: "api", State: cstore.Received, ParentID: cstore.Of(parent), Origin: cstore.Of(cstore.Subtask),
		DependsOn: []string{"schema"}}
	requests := []*cstore.WorkRequest{schema, api}
	unfinished := UnfinishedDependencies(api, requests, nil, nil)
	if len(unfinished) != 1 || unfinished[0].ID != "schema" {
		t.Fatalf("unfinished = %v", unfinished)
	}
	if !RequestFinished(schema, nil, nil) {
		t.Fatal("a cancelled subtask has not ended for its parent")
	}
	// A dependency that merged, or the latest revision of an answered one that ended without a change, finishes.
	runID, schemaID := "run", "schema"
	merged := []*Pull{{RunID: runID, Remote: cstore.RemotePull{State: cstore.RemotePullStateMerged}}}
	runs := []*cstore.RunsClass{{ID: runID, RequestID: &schemaID}}
	if len(UnfinishedDependencies(api, requests, runs, merged)) != 0 {
		t.Fatal("a merged dependency is unfinished")
	}
	answered := &cstore.WorkRequest{ID: "schema-2", State: cstore.WorkRequestStateNoChange, PredecessorID: &schemaID}
	if len(UnfinishedDependencies(api, append(requests, answered), nil, nil)) != 0 {
		t.Fatal("the latest revision of a dependency that ended without a change is unfinished")
	}
}

func TestPassedTicketWorkFollowsTheChangedPremise(t *testing.T) {
	for _, item := range []struct {
		reasons []string
		want    string
	}{
		{nil, ""},
		{[]string{SupersededRevision, SourceMoved}, ""},
		{[]string{SourceMoved}, PassedTicketAnalysis},
		{[]string{ModelReplaced}, PassedTicketAnalysis},
		{[]string{decisionBasisChanged("Filter")}, PassedTicketDecision},
		{[]string{decisionBasisChanged("Filter"), OntologySwitched}, PassedTicketAnalysis},
	} {
		if got := PassedTicketWork(item.reasons); got != item.want {
			t.Errorf("%q: %q, want %q", item.reasons, got, item.want)
		}
	}
}

func TestReviewRetryWaitsForConsecutiveFailures(t *testing.T) {
	failed := func(created float64, stage string) *cstore.RunsClass {
		return &cstore.RunsClass{Kind: cstore.RunKindAnalysis, Status: cstore.RunStatusFailed, Stage: stage,
			CreatedAt: created, UpdatedAt: created + 5}
	}
	if due := ReviewRetryDue([]*cstore.RunsClass{{Kind: cstore.RunKindAnalysis, Status: cstore.RunStatusCompleted, CreatedAt: 3}}); due != nil {
		t.Fatalf("a completed review is retried at %v", *due)
	}
	// Two consecutive failures after a budget exhaustion: 10 s × 2.
	due := ReviewRetryDue([]*cstore.RunsClass{failed(1, "budget_exhausted"), failed(3, "failed"), failed(2, "failed")})
	if due == nil || *due != 3+5+20_000 {
		t.Fatalf("due = %v", due)
	}
	capped := failed(4, "failed")
	limit := 15_000.0
	capped.Profile.Factory = &cstore.ProfileFactory{Agent: &cstore.ProfileFactoryAgent{RetryBackoffMaxMS: &limit}}
	if due := ReviewRetryDue([]*cstore.RunsClass{failed(1, "failed"), failed(2, "failed"), capped}); due == nil || *due != 4+5+15_000 {
		t.Fatalf("capped due = %v", due)
	}
	if due := ReviewRetryDue([]*cstore.RunsClass{failed(1, "template_error")}); due != nil {
		t.Fatalf("a template error is retried at %v", *due)
	}
}

// Two owners answering the same revision at once record one answer revision; the identical resend answers it.
func TestConcurrentAnswersRecordOneRevision(t *testing.T) {
	f, c := fixtureCaseNamed(t, "answer: answered")
	h := newHarness(t, f, c)
	user, err := h.ctx.User(t.Context(), "admin")
	if err != nil {
		t.Fatal(err)
	}
	requests := NewRequests(h.ctx, directTickets{}, &approvals{ctx: h.ctx})
	id, _ := object(t, c.Args).String("id")
	body := member(object(t, c.Args), "body")
	var wait sync.WaitGroup
	answers := make([]Request, 2)
	failures := make([]error, 2)
	for i := range answers {
		wait.Go(func() { answers[i], failures[i] = requests.Answer(t.Context(), user, h.projectID(), id, body) })
	}
	wait.Wait()
	for _, err := range failures {
		if err != nil {
			t.Fatalf("answer: %v", err)
		}
	}
	if answers[0].Value.ID != answers[1].Value.ID {
		t.Fatalf("two revisions: %s, %s", answers[0].Value.ID, answers[1].Value.ID)
	}
	all, err := listRecords[cstore.WorkRequest](t.Context(), h.store, "requests", nil)
	if err != nil {
		t.Fatal(err)
	}
	successors := 0
	for _, item := range all {
		if text(item.Value.PredecessorID) == id {
			successors++
		}
	}
	if successors != 1 {
		t.Fatalf("%d answer revisions", successors)
	}
	// A different answer to the answered revision changes nothing.
	if _, err := requests.Answer(t.Context(), user, h.projectID(), id, jsjson.Obj("revision", member(body.(*jsjson.Object), "revision"),
		"body", "Within 14 days.")); codeOf(err) != string(domain.Conflict) {
		t.Fatalf("a second answer: %v", err)
	}
}
