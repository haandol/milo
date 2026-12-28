package ticketshandler

import (
	"context"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

func pointer(value string) *string { return &value }

// tests/ticket-policy.test.ts, "applies required labels without active states, and the state only under them":
// required labels keep work waiting without active states, and with neither nothing does.
func TestTicketKeepsWaitingByLabelsAndStates(t *testing.T) {
	snapshot := func(state string, labels []string) *cstore.TicketSnapshot {
		return &cstore.TicketSnapshot{Identifier: pointer("ABC-7"), State: &state, Labels: labels, ObservedAt: 1}
	}
	labelsOnly := &ticket.Tracker{RequiredLabels: []string{"agent"}, TerminalStates: []string{"Done"}}
	if TicketKeepsWaiting(snapshot("Backlog", []string{"agent"}), labelsOnly, nil) {
		t.Error("a ticket with the required label waits")
	}
	if !TicketKeepsWaiting(snapshot("Backlog", []string{"bug"}), labelsOnly, nil) {
		t.Error("a ticket without the required label does not wait")
	}
	if TicketKeepsWaiting(snapshot("Backlog", []string{}), &ticket.Tracker{TerminalStates: []string{"Done"}}, nil) {
		t.Error("a ticket waits under no selection")
	}
	// A state Milo wrote counts as active, under named active states.
	active := &ticket.Tracker{ActiveStates: []string{"Todo"}, States: &cstore.ProfileFactoryTrackerStates{Started: pointer("Doing")}}
	if !TicketKeepsWaiting(snapshot("Doing", nil), active, nil) {
		t.Error("a ticket outside the active states does not wait")
	}
	written := &cstore.TicketStatusRecord{WrittenState: cstore.Of("Doing")}
	if TicketKeepsWaiting(snapshot("Doing", nil), active, written) {
		t.Error("a ticket in the state Milo wrote waits")
	}
	if TicketKeepsWaiting(nil, active, nil) {
		t.Error("a request without a ticket waits")
	}
}

// tests/ticket-write-back.test.ts, "shows only fixed text, links, tiers and counts": a split request shows its
// progress and none of its text.
func TestTicketViewShowsOnlyFixedTextLinksTiersAndCounts(t *testing.T) {
	request := &cstore.WorkRequest{ID: "r", ProjectID: "p", Revision: 1, CreatedAt: 1, UpdatedAt: 1, Title: "secret title",
		Body: "secret body", InitiatorID: "a", LogicalKey: "k",
		Source: cstore.WorkRequestSource{Provider: "github", ObjectID: "1", Revision: "1"}, State: cstore.Split, DecisionIDS: []string{}}
	view := ViewTicket([]*cstore.WorkRequest{request}, nil, nil, &Children{Finished: 1, Total: 3}, TicketReviewState{}, false)
	if view == nil || view.Stage == nil || *view.Stage != cstore.TicketStatusRecordStageStarted || view.TicketReview != nil ||
		!slices.Equal(view.Lines, []string{"- 단계: 하위 작업 진행 중 (1/3 끝남)"}) {
		t.Fatalf("view %+v", view)
	}
	if body := TicketBody(view); body != "**Milo 진행 상황**\n- 단계: 하위 작업 진행 중 (1/3 끝남)\n\n"+TicketMarker {
		t.Fatalf("body %q", body)
	}
}

// A request planning returned waits for its ticket: the comment says why and what the requester does, also after a
// newer revision's own planning, and a request that waits for a decision says that instead.
func TestTicketViewTellsWhyPlanningReturnedTheRequest(t *testing.T) {
	const reason = "the file the scenario edits does not exist"
	change := func(requestID string, updatedAt float64, problems ...cstore.RunPlanReviewProblem) *cstore.RunsClass {
		planning := cstore.RunPhasePlanning
		return &cstore.RunsClass{ID: "run-" + requestID, RequestID: &requestID, Kind: cstore.RunKindChange,
			Status: cstore.AwaitingUser, Stage: "scope_review", Phase: &planning, CreatedAt: updatedAt, UpdatedAt: updatedAt,
			PlanReview: cstore.Of(cstore.RunPlanReview{At: 1, Problems: problems})}
	}
	disputed := cstore.RunPlanReviewProblem{ScenarioID: "s", Reason: reason}
	latest := waitingRequest(cstore.NeedsDecision)
	earlier := waitingRequest(cstore.WorkRequestStateCancelled)
	earlier.ID, earlier.CreatedAt = "earlier", 0
	for _, item := range []struct {
		name     string
		runs     []*cstore.RunsClass
		labelled bool
		reason   bool
		label    bool
	}{
		{"while the label is on", []*cstore.RunsClass{change("r", 2, disputed)}, true, true, true},
		{"without a label", []*cstore.RunsClass{change("r", 2, disputed)}, false, true, false},
		{"an earlier revision's planning", []*cstore.RunsClass{change("earlier", 1, disputed)}, true, false, false},
		{"a decision", nil, true, false, false},
	} {
		t.Run(item.name, func(t *testing.T) {
			view := ViewTicket([]*cstore.WorkRequest{earlier, latest}, item.runs, nil, nil, TicketReviewState{Labelled: item.labelled}, false)
			if view == nil {
				t.Fatal("no view")
			}
			body := TicketBody(view)
			if strings.Contains(body, reason) != item.reason || strings.Contains(body, "라벨을 떼면") != item.label {
				t.Fatalf("body %q", body)
			}
		})
	}
}

// landing is a periodic poll's pass: it writes each page's records through Apply, or refuses them.
type landing struct {
	refuse  error
	applied int
	sent    int
	took    []int
}

func (l *landing) Apply(ctx context.Context, work func(ctx context.Context) error) error {
	l.applied++
	if l.refuse != nil {
		return l.refuse
	}
	return work(ctx)
}

func (l *landing) Sending()       { l.sent++ }
func (l *landing) Took(count int) { l.took = append(l.took, count) }

// recordedCase is the first recorded call that keep accepts.
func recordedCase(t *testing.T, keep func(c serviceCase) bool) (*services, serviceCase) {
	t.Helper()
	f, err := loadedServices()
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range f.Cases {
		if keep(c) {
			return f, c
		}
	}
	t.Fatal("no recorded call of the kind")
	return nil, serviceCase{}
}

func pagesOf(c serviceCase) int {
	pages := 0
	for _, call := range c.Tracker {
		if call.Operation == "poll" {
			pages++
		}
	}
	return pages
}

// A periodic poll whose pass writes its pages writes what one without a pass does, each page's events and cursor through
// the pass, told before each page's request and of what each page took in (tests/poll-across-ticks.test.ts
// drives the pass itself; the landing is the tracker reads' own).
func TestPollWritesEachPageThroughItsLanding(t *testing.T) {
	f, c := recordedCase(t, func(c serviceCase) bool {
		return c.Call == "pollScheduled" && c.Failure == nil && pagesOf(c) >= 1 && string(c.Result) != "0" && len(c.Hooks) == 0
	})
	db := apitest.NewDatabase(t)
	s := db.Store()
	reset(t, f, c, s, db)
	ctx, tracker := replayContext(t, c, s)
	args := jsValue(t, c.Args).(*jsjson.Object)
	id, _ := args.String("id")
	until, _ := args.Number("until")
	pass := &landing{}
	count, err := NewIntake(ctx).PollScheduled(t.Context(), id, int64(until), pass)
	if err != nil {
		t.Fatal(err)
	}
	if want := jsValue(t, c.Result).(float64); float64(count) != want {
		t.Errorf("took in %d, want %v", count, want)
	}
	expectRecords(t, f, c, s, *c.After)
	sum := 0
	for _, taken := range pass.took {
		sum += taken
	}
	if pages := pagesOf(c); pass.sent != pages || pass.applied != pages || len(pass.took) != pages || sum != count {
		t.Errorf("pass: %d sent, %d applied, took %v, for %d pages taking %d", pass.sent, pass.applied, pass.took, pages, count)
	}
	if len(tracker.mismatch) > 0 {
		t.Errorf("tracker calls: %v", tracker.mismatch)
	}
}

// A periodic poll whose pass let it go ends at its first page, takes nothing in and records nothing, its failure
// included.
func TestPollEndsWhereItsLandingRefuses(t *testing.T) {
	f, c := recordedCase(t, func(c serviceCase) bool {
		return c.Call == "pollScheduled" && c.Failure == nil && pagesOf(c) >= 1 && string(c.Result) != "0" && len(c.Hooks) == 0
	})
	db := apitest.NewDatabase(t)
	s := db.Store()
	reset(t, f, c, s, db)
	c.Tracker = c.Tracker[:1]
	ctx, _ := replayContext(t, c, s)
	args := jsValue(t, c.Args).(*jsjson.Object)
	id, _ := args.String("id")
	until, _ := args.Number("until")
	pass := &landing{refuse: domain.NewError(domain.NotReady)}
	if _, err := NewIntake(ctx).PollScheduled(t.Context(), id, int64(until), pass); codeOf(err) != domain.NotReady {
		t.Fatalf("poll = %v, want not_ready", err)
	}
	// The page's writes and then the failure's were refused.
	if pass.applied != 2 || pass.sent != 1 || len(pass.took) != 0 {
		t.Errorf("pass: %d applied, %d sent, took %v", pass.applied, pass.sent, pass.took)
	}
	expectRecords(t, f, c, s, *c.Before)
}

// Writing back every project's tickets writes what writing back the project's does, and starts no ticket's write
// at or after its bound.
func TestReconcileAllWritesEveryActiveProjectWithinItsBound(t *testing.T) {
	f, c := recordedCase(t, func(c serviceCase) bool {
		if c.Call != "reconcile" || c.Failure != nil || len(c.Tracker) < 2 || c.Before == nil {
			return false
		}
		projects := f0(t).States[*c.Before]["projects"]
		return len(projects) == 1 && strings.Contains(f0(t).Records[projects[0]], `"status":"active"`)
	})
	db := apitest.NewDatabase(t)
	s := db.Store()
	reset(t, f, c, s, db)
	ctx, tracker := replayContext(t, c, s)
	service := NewTicketWriteBack(ctx)
	if err := service.ReconcileAll(t.Context(), float64(c.Now)); err != nil {
		t.Fatal(err)
	}
	if tracker.next != 0 {
		t.Fatalf("%d tracker calls at the bound", tracker.next)
	}
	expectRecords(t, f, c, s, *c.Before)
	if err := service.ReconcileAll(t.Context(), Unbounded); err != nil {
		t.Fatal(err)
	}
	if len(tracker.mismatch) > 0 || tracker.next != len(tracker.calls) {
		t.Errorf("tracker calls: %d of %d, %v", tracker.next, len(tracker.calls), tracker.mismatch)
	}
	expectRecords(t, f, c, s, *c.After)
}

func f0(t *testing.T) *services {
	f, err := loadedServices()
	if err != nil {
		t.Fatal(err)
	}
	return f
}
