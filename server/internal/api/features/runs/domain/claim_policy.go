package runsdomain

import (
	"cmp"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
)

// QueuedWork is waiting work as the claim orders it: the run and its request's ticket, if any (nil without
// one).
type QueuedWork struct {
	Run    *cstore.RunsClass
	Ticket *cstore.TicketSnapshot
}

// ClaimOrder is the order in which waiting work starts, negative when a goes first: work that improves the
// factory itself (a pattern review, an improvement request or a benchmark replay) only after waiting request
// work; then by its ticket's priority, the older ticket and the identifier; work without a ticket has no
// priority, and equal work starts oldest first.
func ClaimOrder(a, b QueuedWork) int {
	if order := cmp.Compare(improvesFactory(a.Run), improvesFactory(b.Run)); order != 0 {
		return order
	}
	if order := ticket.CompareWorkPriority(a.Ticket, b.Ticket); order != 0 {
		return order
	}
	return cmp.Compare(a.Run.CreatedAt, b.Run.CreatedAt)
}

// improvesFactory is 1 for a benchmark replay or a run of the factory loop, 0 for any other work.
func improvesFactory(run *cstore.RunsClass) int {
	if run.Benchmark != nil || factoryLoopRun(run) {
		return 1
	}
	return 0
}

// factoryLoopRun is the factory loop's FactoryLoopRun (a pattern review, or an improvement request: a change
// run with an improvement), restated here because the factory loop's domain package imports this one.
func factoryLoopRun(run *cstore.RunsClass) bool {
	return (run.Kind == cstore.RunKindChange && run.Improvement != nil) ||
		(run.Kind == cstore.RunKindReview && (run.RequestID == nil || *run.RequestID == ""))
}

// CountedWork is work as the concurrency limits count it: its identity and its project.
type CountedWork struct {
	ID        string
	ProjectID string
}

// ConcurrencyLimits are the operational settings the concurrency limits read: the project's own concurrency
// and the limit of each normalized ticket state.
type ConcurrencyLimits struct {
	MaxConcurrent        float64
	MaxConcurrentByState map[string]float64
}

// ConcurrencyCapped reports whether a project's operational settings leave no place for run among live work:
// the project's own concurrency, or the limit of its ticket's current state, counted by the state of each of
// the project's other live work. counted gives a work's identity and project. stateOf answers a work's
// normalized ticket state (nil without a ticket); it is asked only about the project's work and only when the
// state limit applies.
func ConcurrencyCapped[T any](run T, live []T, counted func(T) CountedWork, settings ConcurrencyLimits,
	stateOf func(T) *string) bool {
	self := counted(run)
	var own []T
	for _, item := range live {
		if work := counted(item); work.ProjectID == self.ProjectID && work.ID != self.ID {
			own = append(own, item)
		}
	}
	if float64(len(own)) >= settings.MaxConcurrent {
		return true
	}
	state := stateOf(run)
	if state == nil {
		return false
	}
	limit, ok := settings.MaxConcurrentByState[*state]
	if !ok {
		return false
	}
	count := 0
	for _, item := range own {
		if other := stateOf(item); other != nil && *other == *state {
			count++
		}
	}
	return float64(count) >= limit
}
