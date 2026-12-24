package runshandler

import (
	"context"
	"encoding/json"
	"sync"

	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Approvals are the projects feature's decision approval rules the runs and their results follow
// (projectshandler.Approvals): the rules the candidate results check decisions against, the freeze of a
// request's approved decisions when code work is admitted, and the check that a run's frozen decisions still
// hold. Every call runs in the caller's transaction.
type Approvals interface {
	DecisionApprovals
	// ApprovedDecisions freezes the approved decisions with the ids and every prerequisite, ordered by id.
	ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error)
	// AssertFrozenDecisions fails with conflict unless the run's decisions, approved as they are now, are still
	// the revisions the run froze.
	AssertFrozenDecisions(ctx context.Context, run *cstore.RunsClass) error
}

// Runs is a project's runs: their admission, claim, steps, execution, stops and recovery. The methods are
// spread over the files that own each responsibility (run_admission.go, run_dispatch.go, run_steps.go,
// run_execution.go, run_rounds.go, run_stops.go, run_lifecycle.go, run_recovery.go, pull_task_execution.go);
// every call between them goes through methods of Runs. Exported methods are the entry points other features,
// the routes and the control service call; the others are internal to the runs feature.
//
// The hooks are composed by the wiring that owns what they do; a nil hook does nothing. A hook receives the run
// as stored when the hook is called.
type Runs struct {
	ctx        *platform.Context
	approvals  Approvals
	Candidates *CandidateResults

	mu sync.Mutex
	// running is the work this process executes, by run.
	running  map[string]*execution
	stopping bool
	failure  error
	// judging serializes the judgements of stops in this process (see JudgeStops).
	judging sync.Mutex
	// snapshots are the source snapshots this process read, for the steps that follow a running round.
	snapshots snapshotCache

	// OnChange publishes a change run whose work ended with changes.
	OnChange func(ctx context.Context, run *cstore.RunsClass) error
	// PullTasks executes admitted pull request reviews and re-checks; composed by the wiring that owns review
	// tiers.
	PullTasks PullTaskExecutor
	// OnBenchmark records a benchmark replay's outcome in its comparison once it ended, whatever the outcome.
	OnBenchmark func(ctx context.Context, run *cstore.RunsClass) error
	// OnImprovementEvaluation starts or continues the benchmark comparison an improvement request's evaluation
	// is.
	OnImprovementEvaluation func(ctx context.Context, runID string) error
	// OnPullTask continues review-tier processing once a pull request task ended, whatever its outcome.
	OnPullTask func(ctx context.Context, run *cstore.RunsClass) error
	// BeforeRetry reads the ticket of a due retry its conductor is about to claim again and applies its state,
	// answering false when the read failed; composed by the wiring that owns tickets.
	BeforeRetry func(ctx context.Context, run *cstore.RunsClass) (bool, error)
	// OnEnded observes where a run's execution stopped: started is when this execution segment began (an
	// earlier step's claim included), nil for a run that ended without executing again; earlierRounds how many
	// rounds the run had when the observing step began; ended false when the run was requeued meanwhile or the
	// step detached after recording the first round; firstEnd false when an earlier write already ended the run
	// and counted that end. Observation only: it never fails the run.
	OnEnded func(run *cstore.RunsClass, started *float64, earlierRounds float64, ended, firstEnd bool)
	// OnRound receives the model calls of each execution a run's work made, from a workflow round, a pull
	// request task or an improvement batch, once the round's outcome is recorded, for the round's agent trace.
	OnRound func(ctx context.Context, run *cstore.RunsClass, round runtimeplatform.ModelCallRound) error
	// OnReviewCollected receives a review round of no run, a rubric validation's case review, whose output a
	// call collected without following it, for its validation's agent trace.
	OnReviewCollected func(ctx context.Context, round runtimeplatform.ModelCallRound) error

	// spawner starts a run's execution in this process; nil spawns it (tests record the spawn instead).
	spawner func(id string, step ExecutionStep)
	// resultObject is a runner's work result as the JSON object the candidate results read; nil reads it as
	// the runtime contract's value, in that type's field order (tests keep the key order a recorded runner
	// answered in).
	resultObject func(result *runtimeplatform.WorkResult) *jsjson.Object
	// pullTaskObject is a pull request task's answer as the JSON object spread over its run; nil sets the
	// outcome's members as pullTaskOutcome does (tests keep the key order a recorded executor answered in).
	pullTaskObject func(outcome *PullTaskOutcome) *jsjson.Object
}

// execution is one execution of a run in this process: signal ends when it is asked to stop, with the cause
// abort gave it (a *Stop names when its termination grace began), and done closes once it ended.
type execution struct {
	signal context.Context
	abort  context.CancelCauseFunc
	done   chan struct{}
}

// newExecution is an execution whose signal derives from ctx's values, but not its cancellation.
func newExecution(ctx context.Context) *execution {
	signal, abort := context.WithCancelCause(context.WithoutCancel(ctx))
	return &execution{signal: signal, abort: abort, done: make(chan struct{})}
}

// aborted reports whether the execution was asked to stop.
func (e *execution) aborted() bool { return e.signal.Err() != nil }

// NewRuns is the runs of the context, with the approval rules runs and their results follow and the review
// feature's acceptance of a review's assessment.
func NewRuns(c *platform.Context, approvals Approvals, acceptReview ReviewAcceptance) *Runs {
	return &Runs{ctx: c, approvals: approvals, Candidates: NewCandidateResults(c, approvals, acceptReview),
		running: map[string]*execution{}}
}

// EnqueueOptions name the review a review or guided run works from (runsdomain.ReviewWork).
type EnqueueOptions = runsdomain.ReviewWork

// PullTask is a task of one Milo pull request: its kind (pull_review, pull_check, pull_land or pull_repair), the
// exact remote state it is for and, for a CI repair, the failing required CI as JSON values in the caller's key
// order (nil for none).
type PullTask struct {
	PullID      string
	Kind        cstore.RunKind
	HeadSHA     string
	BaseSHA     string
	Fingerprint string
	Failures    []any
}

// Settlement is an administrator's settlement of an unconfirmed end: the run revision they reviewed and why.
type Settlement struct {
	Revision float64
	Reason   string
}

// DispatchOptions tune a dispatcher pass. Picks, when set, answers how queued work that would take a free place
// now is claimed (see ClaimPick).
type DispatchOptions struct {
	Picks func(ctx context.Context, run *cstore.RunsClass) (ClaimPick, error)
}

// Idle waits until no execution of this process runs, answers the failure that stopped its admission, and then
// lets review targets follow their runs.
func (r *Runs) Idle(ctx context.Context) error {
	for {
		r.mu.Lock()
		var waiting []*execution
		for _, work := range r.running {
			waiting = append(waiting, work)
		}
		r.mu.Unlock()
		if len(waiting) == 0 {
			break
		}
		for _, work := range waiting {
			<-work.done
		}
	}
	if failure := r.failed(); failure != nil {
		return failure
	}
	return reviewhandler.SyncReviewTargets(ctx, r.ctx, nil)
}

// Close stops this process's admission, asks every execution it runs to stop and waits for them (see Idle).
func (r *Runs) Close(ctx context.Context) error {
	r.mu.Lock()
	r.stopping = true
	for _, work := range r.running {
		work.abort(nil)
	}
	r.mu.Unlock()
	return r.Idle(ctx)
}

// failed is the failure that stopped this process's admission, nil while it admits.
func (r *Runs) failed() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.failure
}

// isStopping reports whether this process admits no more work.
func (r *Runs) isStopping() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.stopping
}

// runningWork is the execution of the run this process runs, nil for none.
func (r *Runs) runningWork(id string) *execution {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.running[id]
}

// runningEntry is one execution this process runs, with its run.
type runningEntry struct {
	id   string
	work *execution
}

// runningNow are the executions this process runs now, in no particular order.
func (r *Runs) runningNow() []runningEntry {
	r.mu.Lock()
	defer r.mu.Unlock()
	entries := make([]runningEntry, 0, len(r.running))
	for id, work := range r.running {
		entries = append(entries, runningEntry{id: id, work: work})
	}
	return entries
}

// runRecord is a run as read: its contract value and its record in stored key order.
type runRecord = entry[cstore.RunsClass]

// nowMS is the context's clock as a JSON number.
func (r *Runs) nowMS() float64 { return float64(r.ctx.Now()) }

func (r *Runs) requireRun(ctx context.Context, id string) (*runRecord, error) {
	return requireEntry[cstore.RunsClass](ctx, r.ctx, "runs", id)
}

// getRun is the run with the id, nil when there is none.
func (r *Runs) getRun(ctx context.Context, id string) (*runRecord, error) {
	return getEntry[cstore.RunsClass](ctx, r.ctx, "runs", id)
}

// putRun writes the run record at the expected revision and answers it as stored.
func (r *Runs) putRun(ctx context.Context, object *jsjson.Object, expected float64) (*runRecord, error) {
	return putEntry[cstore.RunsClass](ctx, r.ctx, "runs", object, expected)
}

// listRuns are the project's runs (every project's when projectID is nil) in the store's order.
func (r *Runs) listRuns(ctx context.Context, projectID *string) ([]*runRecord, error) {
	return listEntries[cstore.RunsClass](ctx, r.ctx, "runs", projectID)
}

// listEntries are the records of kind of the project (every project's when projectID is nil) in the store's
// order.
func listEntries[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]*entry[T], error) {
	raws, err := c.Store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	out := make([]*entry[T], len(raws))
	for i, raw := range raws {
		if out[i], err = parseEntry[T](kind, raw); err != nil {
			return nil, err
		}
	}
	return out, nil
}

// runValues are the contract values of runs, in order.
func runValues(runs []*runRecord) []*cstore.RunsClass {
	out := make([]*cstore.RunsClass, len(runs))
	for i, run := range runs {
		out[i] = run.value
	}
	return out
}

// raw is a record as stored.
func (e *entry[T]) raw() json.RawMessage { return jsjson.MustStringify(e.object) }

// spread sets each member of patch on object in patch's order, as a JavaScript object spread does: a key the
// object has keeps its place, a new one is appended. It answers object.
func spread(object, patch *jsjson.Object) *jsjson.Object {
	for _, key := range patch.Keys() {
		value, _ := patch.Get(key)
		object.Set(key, value)
	}
	return object
}

// activeStatus reports whether a run of the status has not ended: it may still be claimed, run or resumed.
func activeStatus(status cstore.RunStatus) bool {
	for _, active := range ActiveStatuses {
		if status == active {
			return true
		}
	}
	return false
}
