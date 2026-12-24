// Package ports holds the API platform's ports that are not the canonical store's: the conductors that advance
// admitted runs. The canonical store's ports are the Go store itself (package store).
package ports

import "context"

// ConductorPort is the conductors that advance admitted runs step by step, one per claimed run: on AWS one Step
// Functions execution each, named by the conductor's identity. The control service records the identity in the
// run's claim; the conductor itself is only the path its steps take, never canonical state.
type ConductorPort interface {
	// Start starts conductor for run runID. Starting the same conductor again neither fails nor starts a second
	// one, so a start whose answer was lost can simply be repeated.
	Start(ctx context.Context, runID, conductor string) error
	// Live answers the identities of the conductors still running. known is false when that cannot be
	// established now; live is then nil.
	Live(ctx context.Context) (live map[string]struct{}, known bool, err error)
}

// FirstStepTimer is implemented by a ConductorPort whose conductors take a time other than
// ConductorFirstStepMS to take their first step once recorded.
type FirstStepTimer interface {
	FirstStepMS() int64
}

// FirstStepMS is how long a conductor the port starts may take, once recorded, to take its first step, which is
// when it stops the work it follows: the port's own time when it states one, ConductorFirstStepMS otherwise.
func FirstStepMS(port ConductorPort) int64 {
	if timer, ok := port.(FirstStepTimer); ok {
		return timer.FirstStepMS()
	}
	return ConductorFirstStepMS
}

// Next is what a conductor does after a step.
type Next string

// The steps a conductor takes next.
const (
	// Continue takes the next step after a short wait.
	Continue Next = "continue"
	// Wait waits until a time (a retry's due time) before the next step.
	Wait Next = "wait"
	// End ends the conductor: the run no longer needs it.
	End Next = "end"
)

// StepOutcome is what a conductor does after a step; Until is the time (milliseconds since the epoch) a Wait
// waits for and is zero otherwise.
type StepOutcome struct {
	Next  Next
	Until int64
}

const (
	// StepSliceMS is how long, at most, a step follows the run's work before it ends and leaves the work running: a
	// step ends as soon as the work answered that it runs on, and follows it this long only while it ends, stops,
	// stalls or goes unanswered.
	StepSliceMS = 30_000
	// ConductorTakeoverMS is how long a recorded conductor may be not running before a new one replaces it.
	ConductorTakeoverMS = 120_000
	// ConductorFirstStepMS is how long a new conductor may take, once recorded, to take its first step — a state
	// machine execution's start and the first invocation of the conductor step, which may have to start a
	// container — which is when it stops the work it follows. Work whose stop deadline is closer than this gets
	// no new conductor: it is marked as having an unconfirmed end by its deadline instead.
	ConductorFirstStepMS = 10_000
	// ListedRejudgeMS is how soon work that has to stop, and that a conductor the running executions list is
	// left to, is judged again: the list may lag behind that conductor's end when the notice of the end was lost.
	ListedRejudgeMS = 10_000
	// StoppedAdmissionMS is how long ago an admitted external write must have been last recorded to belong to an
	// invocation that has ended: no entry that admits one (the API, a conductor step, a dispatcher pass) runs
	// longer than 15 minutes, the Lambda limit, so a minute more leaves no invocation that could still send it.
	StoppedAdmissionMS = 16 * 60_000
)

// The announcement of a committed change that starts a dispatcher pass; it carries no data beyond the installation's namespace, and no authority.
const (
	ControlEventSource = "milo.control"
	ControlEventType   = "Milo state changed"
)
