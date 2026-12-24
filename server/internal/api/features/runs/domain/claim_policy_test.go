package runsdomain

import (
	"reflect"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The cases of tests/claim-policy.test.ts.

func queuedRun(id string, over func(*cstore.RunsClass)) *cstore.RunsClass {
	request := "request-" + id
	run := &cstore.RunsClass{ID: id, Kind: cstore.RunKindChange, RequestID: &request}
	if over != nil {
		over(run)
	}
	return run
}

func queuedTicket(priority, createdAt *float64, identifier string) *cstore.TicketSnapshot {
	return &cstore.TicketSnapshot{Priority: priority, CreatedAt: createdAt, Identifier: &identifier}
}

func number(value float64) *float64 { return &value }

func claimed(work []QueuedWork) []string {
	sorted := slices.Clone(work)
	slices.SortStableFunc(sorted, ClaimOrder)
	ids := make([]string, len(sorted))
	for i, item := range sorted {
		ids[i] = item.Run.ID
	}
	return ids
}

func TestStartsRequestWorkByTicketPriorityThenTheOlderTicketThenTheIdentifier(t *testing.T) {
	got := claimed([]QueuedWork{
		{Run: queuedRun("none", nil)},
		{Run: queuedRun("p3", nil), Ticket: queuedTicket(number(3), number(10), "T-3")},
		{Run: queuedRun("p1-new", nil), Ticket: queuedTicket(number(1), number(20), "T-2")},
		{Run: queuedRun("p1-old", nil), Ticket: queuedTicket(number(1), number(5), "T-9")},
		{Run: queuedRun("p1-same-b", nil), Ticket: queuedTicket(number(1), number(5), "T-b")},
	})
	if want := []string{"p1-old", "p1-same-b", "p1-new", "p3", "none"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

func TestStartsEqualWorkOldestFirst(t *testing.T) {
	got := claimed([]QueuedWork{
		{Run: queuedRun("later", func(r *cstore.RunsClass) { r.CreatedAt = 2 })},
		{Run: queuedRun("earlier", func(r *cstore.RunsClass) { r.CreatedAt = 1 })},
	})
	if want := []string{"earlier", "later"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

func TestStartsWorkThatImprovesTheFactoryOnlyAfterWaitingRequestWork(t *testing.T) {
	replay := queuedRun("replay", func(r *cstore.RunsClass) {
		r.Kind = cstore.RunKindAnalysis
		r.Benchmark = &cstore.RunBenchmark{}
	})
	review := queuedRun("review", func(r *cstore.RunsClass) {
		r.Kind = cstore.RunKindReview
		r.RequestID = nil
		r.CreatedAt = 1
	})
	request := queuedRun("request", func(r *cstore.RunsClass) { r.CreatedAt = 9 })
	got := claimed([]QueuedWork{
		{Run: replay},
		{Run: review},
		{Run: request, Ticket: queuedTicket(number(4), number(9), "T-1")},
	})
	if want := []string{"request", "replay", "review"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
	// An improvement request is the factory loop's work too, and a review of a request is not.
	improvement := queuedRun("improvement", func(r *cstore.RunsClass) { r.Improvement = &cstore.RunImprovement{} })
	requestReview := queuedRun("request-review", func(r *cstore.RunsClass) {
		r.Kind = cstore.RunKindReview
		r.CreatedAt = 5
	})
	got = claimed([]QueuedWork{{Run: improvement}, {Run: requestReview}})
	if want := []string{"request-review", "improvement"}; !reflect.DeepEqual(got, want) {
		t.Fatalf("got %v, want %v", got, want)
	}
}

type countedWork struct {
	id, projectID string
	state         *string
}

func work(id, projectID string, state ...string) countedWork {
	item := countedWork{id: id, projectID: projectID}
	if len(state) > 0 {
		item.state = &state[0]
	}
	return item
}

func counted(item countedWork) CountedWork {
	return CountedWork{ID: item.id, ProjectID: item.projectID}
}

func stateOf(item countedWork) *string { return item.state }

func limits(maxConcurrent float64, byState map[string]float64) ConcurrencyLimits {
	if byState == nil {
		byState = map[string]float64{}
	}
	return ConcurrencyLimits{MaxConcurrent: maxConcurrent, MaxConcurrentByState: byState}
}

func TestCountsOnlyTheProjectsOtherLiveWorkAgainstItsOwnConcurrency(t *testing.T) {
	candidate := work("c", "p")
	live := []countedWork{candidate, work("a", "p"), work("x", "other"), work("y", "other")}
	if ConcurrencyCapped(candidate, live, counted, limits(2, nil), stateOf) {
		t.Fatal("capped under a concurrency of 2")
	}
	if !ConcurrencyCapped(candidate, live, counted, limits(1, nil), stateOf) {
		t.Fatal("not capped under a concurrency of 1")
	}
}

func TestLimitsWorkByItsTicketsStateCountedAmongTheProjectsWorkInThatState(t *testing.T) {
	candidate := work("c", "p", "review")
	live := []countedWork{work("a", "p", "review"), work("b", "p", "todo"), work("x", "other", "review")}
	if !ConcurrencyCapped(candidate, live, counted, limits(10, map[string]float64{"review": 1}), stateOf) {
		t.Fatal("not capped by its state's limit")
	}
	if ConcurrencyCapped(candidate, live, counted, limits(10, map[string]float64{"review": 2}), stateOf) {
		t.Fatal("capped below its state's limit")
	}
	// A state without a limit, and work without a ticket, only meet the project's concurrency.
	if ConcurrencyCapped(work("t", "p", "todo"), live, counted, limits(10, map[string]float64{"review": 1}), stateOf) {
		t.Fatal("a state without a limit is capped")
	}
	if ConcurrencyCapped(work("n", "p"), live, counted, limits(10, map[string]float64{"review": 0}), stateOf) {
		t.Fatal("work without a ticket is capped by a state limit")
	}
}

func TestAsksNoStateWhenTheProjectConcurrencyAlreadyDecides(t *testing.T) {
	var asked []string
	candidate := work("c", "p", "review")
	capped := ConcurrencyCapped(candidate, []countedWork{work("a", "p", "review")}, counted,
		limits(1, map[string]float64{"review": 5}), func(item countedWork) *string {
			asked = append(asked, item.id)
			return item.state
		})
	if !capped {
		t.Fatal("not capped by the project's concurrency")
	}
	if len(asked) != 0 {
		t.Fatalf("asked the states of %v", asked)
	}
}
