package runtimeplatform

import (
	"context"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Lifecycle is what a runner tells the step that runs work, and how that step ends.
type Lifecycle struct {
	// Waiting reports that the work waits before the runner's queue; nil ignores it.
	Waiting func(ctx context.Context) error
	// Started reports that the runner is about to start the work as execution workID and answers the
	// remaining allowance in milliseconds. The caller records the identity before anything is sent, so a later
	// step can follow the same execution.
	Started func(ctx context.Context, workID string) (float64, error)
	// Tokens answers, right after Started, the tokens left in the caller's allowance, which a work execution
	// stops at (its model gateway refuses further calls); nil, or a nil answer, sets no limit.
	Tokens func(ctx context.Context) (*float64, error)
	// Sending checks, inside the transaction that records execution workID as sent, that the caller still waits
	// for it (its run still runs it, as the current step's check sees it); an error sends nothing and fails the
	// call with ErrStartRefused. Nil checks only the record and the step.
	Sending func(ctx context.Context, workID string) error
	// Detach ends with the caller's step; nil never ends. Once it ends the runner stops waiting for a session
	// or following a started execution and fails with ErrWorkDetached; a started execution keeps running and is
	// neither cancelled nor stopped. Work not yet sent is not started.
	Detach context.Context
	// Glance ends the caller's step sooner, with Detach: once the work is sent and a status read answered that it
	// is running with nothing for the step to see through — no output to collect, no stop or stall order under
	// way, no read the session left unanswered — the runner fails with ErrWorkDetached as if Detach had ended, and
	// the work keeps running for the next step, which the state machine's wait between steps brings without
	// holding any compute. Without Detach it changes nothing.
	Glance bool
	// Attach is the execution an earlier step started for this call: the runner follows it to its result
	// instead of starting new work, without new grants or a resent start. A call whose recorded execution was
	// never sent fails as an infrastructure failure, so the work starts again from the same point. Empty
	// starts new work.
	Attach string
	// ModelCalls receives the model calls of each execution the call runs once its output is collected,
	// whatever that output holds. Agent-trace evidence only: it is called before the call answers or fails and
	// never changes the answer; nil ignores them.
	ModelCalls func(round ModelCallRound)
}

// CollectedRounds receives the model calls of each output a runner collects, with the run it belongs to (nil
// for work of no run).
type CollectedRounds func(round ModelCallRound, runID *string)

// Recovery is what recovering after a restart did: whether every unfinished execution not followed ended, and
// the followed executions still running.
type Recovery struct {
	Terminated bool
	Followed   []string
}

// Observation is what reading a run's executions again established.
type Observation string

// The observations.
const (
	Ended   Observation = "ended"
	Running Observation = "running"
	Unknown Observation = "unknown"
)

// WorkspaceOwner is the request whose cached workspace a discard removes.
type WorkspaceOwner struct {
	ProjectID string
	RequestID string
}

// Runner is the port the control service runs isolated work through. Inputs are JSON values (jsjson) the
// control service built; it keeps only what the runtime contract defines of them before they are sent.
type Runner interface {
	// Readiness is what the runtime reports about its tools.
	Readiness(ctx context.Context) (ToolReadiness, error)
	// Perform runs one code work round and answers its result with the execution that produced it. Adapters
	// with an internal queue report waiting before it and started only after acquiring a permit.
	Perform(ctx context.Context, input any, lifecycle *Lifecycle) (*WorkResult, error)
	// Assess runs the isolated review of one pull request within its remaining time. The output is candidate
	// evidence: the control service validates it and synthesizes the tier itself.
	Assess(ctx context.Context, input *jsjson.Object, lifecycle *Lifecycle) (*rt.RuntimeReviewResult, error)
	// Check runs the registered development checks on a fixed snapshot without network or credentials.
	Check(ctx context.Context, input *jsjson.Object, lifecycle *Lifecycle) (*rt.RuntimeCheckResult, error)
	// Recover recovers fixed identities after a restart. A live execution in followed is left running for its
	// run to follow and named in the answer; every other unfinished execution is collected or stopped.
	Recover(ctx context.Context, followed map[string]bool, collected CollectedRounds) (Recovery, error)
}

// Sweeper is a Runner that ends every unfinished execution started more than olderThanMS ago that no step
// follows, those in followed excepted.
type Sweeper interface {
	Sweep(ctx context.Context, followed map[string]bool, olderThanMS int64, collected CollectedRounds) error
}

// Observer is a Runner that reads every unfinished execution of a run again by its output and exact status
// only; it never sends start, cancel or stop.
type Observer interface {
	Observe(ctx context.Context, runID string, collected CollectedRounds) (Observation, error)
}

// WorkspaceDiscarder is a Runner that removes the cached workspace of a request that ended, after the adopted
// profile's removal hook (a JSON value, or nil); it is refused while work of the request may still run.
type WorkspaceDiscarder interface {
	DiscardWorkspace(ctx context.Context, owner WorkspaceOwner, hook any) (*rt.RuntimeDiscard, error)
}
