package runshandler

import (
	"context"
	"errors"
	"math"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/sourceproviders"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// unwaitedBaselineSummary is the summary of the incomplete baseline candidate a baseline run records before its
// analysis, with every file of the source waiting for its result.
const (
	unwaitedBaselineSummary = "기준 코드의 전체 파일 목록을 확보했습니다. 분석 결과를 기다립니다."
	unwaitedCoverageReason  = "분석 결과를 기다립니다."
)

// Spawn executes a run in this process; a result write the store fences stops the process's admission
// altogether, leaving the run's durable running state to the next owner's recovery.
func (r *Runs) Spawn(id string, step ExecutionStep) {
	if r.spawner != nil {
		r.spawner(id, step)
		return
	}
	r.spawn(id, step)
}

func (r *Runs) spawn(id string, step ExecutionStep) {
	work := newExecution(context.Background())
	r.mu.Lock()
	r.running[id] = work
	r.mu.Unlock()
	go func() {
		defer func() {
			r.mu.Lock()
			delete(r.running, id)
			r.mu.Unlock()
			close(work.done)
		}()
		if err := r.executeThrough(context.Background(), id, work, step); err != nil {
			code := codeOf(err)
			if code == "" {
				code = domain.InternalError
			}
			r.mu.Lock()
			if r.failure == nil {
				r.failure = domain.NewError(code)
			}
			r.stopping = true
			r.mu.Unlock()
		}
	}()
}

// executeThrough executes a run in a process no conductor steps for: work left as it stands by a write lost to
// contention (see execute) goes on from its stored state, as a conductor's next step continues it.
func (r *Runs) executeThrough(ctx context.Context, id string, work *execution, step ExecutionStep) error {
	err := r.execute(ctx, id, work, step)
	for domain.Contended(err) {
		time.Sleep(contendedPause)
		var plan stepPlan
		if plan, err = r.contendedPlan(ctx, id); err == nil && plan.execution != nil {
			err = r.execute(ctx, id, work, *plan.execution)
		}
	}
	return err
}

// contendedPlan is how work a contended write left as it stands goes on (see stepPlan).
func (r *Runs) contendedPlan(ctx context.Context, id string) (stepPlan, error) {
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return stepPlan{}, err
	}
	return r.stepPlan(ctx, id, run)
}

// contendedTries is how often a step makes a write again that lost every attempt to contention (see
// uncontended) before it leaves the write to a later step.
const contendedTries = 5

// contendedPause is the wait before a process no conductor steps for goes on with contended work.
const contendedPause = time.Second

// contendedWait is the wait after the n-th contended try: 200 ms, doubling.
func contendedWait(n int) time.Duration { return 200 * time.Millisecond << (n - 1) }

// uncontended runs operation, again after a wait while a canonical write it makes is lost to contention, up to
// contendedTries times. Nothing of a lost write was stored and an external write is made under its receipt, so
// running the operation again repeats nothing. Its last failure may still be contention.
func uncontended(ctx context.Context, operation func() error) error {
	for try := 1; ; try++ {
		err := operation()
		if !domain.Contended(err) || try == contendedTries {
			return err
		}
		timer := time.NewTimer(contendedWait(try))
		select {
		case <-timer.C:
		case <-ctx.Done():
			timer.Stop()
			return err
		}
	}
}

// usage is what the runs sharing the run's allowance used of it by now: active time, live time included, and
// rounds (see budget.Usage).
func (r *Runs) usage(ctx context.Context, run *runRecord) (activeMS, rounds float64, err error) {
	runs, err := r.allowanceRuns(ctx, run)
	if err != nil {
		return 0, 0, err
	}
	return budget.Usage(runs, run.value, r.nowMS())
}

// tokensLeft is the tokens left in the allowance of run id: its token limit less what the allowance's runs
// recorded, never below zero; nil when what they recorded is not known, which starts no work anyway (see
// budget.TokensLeft).
func (r *Runs) tokensLeft(ctx context.Context, id string) (*float64, error) {
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return nil, err
	}
	runs, err := r.allowanceRuns(ctx, run)
	if err != nil {
		return nil, err
	}
	used, known := budget.Tokens(runs, run.value)
	if !known {
		return nil, nil
	}
	left := math.Max(0, budget.TokenLimit(budget.RunBudget(run.value).Limits)-used)
	return &left, nil
}

// allowanceRuns are the runs of the run's project, among which the budget rules find the ones sharing its
// allowance (see budget.Usage, budget.TokensLeft and budget.TokensReached).
func (r *Runs) allowanceRuns(ctx context.Context, run *runRecord) ([]*cstore.RunsClass, error) {
	runs, err := r.listRuns(ctx, &run.value.ProjectID)
	if err != nil {
		return nil, err
	}
	return runValues(runs), nil
}

// phaseUsage adds the tokens of a plan or evaluation that ended without a result to its run, with the round's
// rate-limit windows; a run requeued meanwhile, or a result without usage, changes nothing.
func (r *Runs) phaseUsage(ctx context.Context, id string, result *jsjson.Object) error {
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if current.value.Kind != cstore.RunKindChange || Requeued(current.value) || !jsjson.Truthy(member(result, "usage")) {
			return nil
		}
		_, err = r.putRun(ctx, current.object.Clone().Set("usage", addedUsage(current.value, member(result, "usage"))).
			Set("rateLimits", latestRateLimits(current, member(result, "rateLimits"))).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
}

// stopPhase stops a change run whose plan or evaluation crossed its isolation for manual review: nothing of
// that phase becomes the run's, its tokens stay counted and the build it follows stays the checkpoint; the
// audit records run.phase_stopped. False when the work was requeued, or cancelled meanwhile (it then ends as
// cancelled).
func (r *Runs) stopPhase(ctx context.Context, id string, result *jsjson.Object) (bool, error) {
	stopped := false
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		stopped = false
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if current.value.Kind != cstore.RunKindChange || Requeued(current.value) {
			return nil
		}
		request, err := r.execRequest(ctx, current)
		if err != nil {
			return err
		}
		if current.value.CancelRequested || (request != nil && request.value.State == cstore.WorkRequestStateCancelled) {
			return nil
		}
		now := r.nowMS()
		object := budget.EndedActiveTime(current.object.Clone(), current.value, now).
			Set("usage", addedUsage(current.value, member(result, "usage"))).
			Set("rateLimits", latestRateLimits(current, member(result, "rateLimits"))).
			Set("status", string(cstore.RunStatusFailed)).Set("stage", "isolation_violation").Set("reason", IsolationReason).
			Set("updatedAt", now)
		if _, err := r.putRun(ctx, object, current.value.Revision); err != nil {
			return err
		}
		if err := r.ctx.Store.Audit(ctx, current.value.ProjectID, current.value.ActorID, "run.phase_stopped", id, r.ctx.Now()); err != nil {
			return err
		}
		stopped = true
		return nil
	})
	return stopped, err
}

// execRequest is the run's request, nil for work of no request.
func (r *Runs) execRequest(ctx context.Context, run *runRecord) (*entry[cstore.WorkRequest], error) {
	if run.value.RequestID == nil || *run.value.RequestID == "" {
		return nil, nil
	}
	return requireEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *run.value.RequestID)
}

// execResult is a runner's work result as the JSON object the candidate results read (see Runs.resultObject),
// with the execution that produced it as its workId.
func (r *Runs) execResult(result *runtimeplatform.WorkResult) *jsjson.Object {
	if r.resultObject != nil {
		return r.resultObject(result)
	}
	object, _ := jsonValue(result.RuntimeWorkResult).(*jsjson.Object)
	if object == nil {
		object = jsjson.NewObject()
	}
	if result.WorkID != "" {
		object.Set("workId", result.WorkID)
	}
	return object
}

// execCandidate is a work result's candidate when the runtime contract's candidate schema accepts it, as core's
// candidateSchema parses it (see parsedCandidate).
func execCandidate(value any) (*jsjson.Object, bool) {
	object, ok := value.(*jsjson.Object)
	if !ok || object == nil {
		return nil, false
	}
	if rt.Validate("candidate", jsjson.MustStringify(object)) != nil {
		return nil, false
	}
	return parsedCandidate(object), true
}

// errMalformedCandidate is a candidate the contract's schema refuses where the work needs one: not a public
// failure, so the work ends with internal_error.
var errMalformedCandidate = errors.New("the work result's candidate does not read as a candidate")

// execTemplateRequest is what a work template reads of a request as stored.
func execTemplateRequest(request *cstore.WorkRequest) *profiledomain.TemplateRequest {
	out := &profiledomain.TemplateRequest{ID: request.ID, Title: request.Title, Body: request.Body, Source: request.Source,
		CreatedAt: request.CreatedAt, UpdatedAt: request.UpdatedAt}
	if ticket, ok := request.Ticket.Get(); ok {
		out.Ticket = &ticket
	}
	return out
}

// execReplayedTemplate is what a work template reads of a benchmark replay's case request (see
// ReplayedRequest); nil for other work.
func (r *Runs) execReplayedTemplate(ctx context.Context, run *runRecord) (*profiledomain.TemplateRequest, error) {
	replayed, err := ReplayedRequest(ctx, r.ctx, run.object)
	if err != nil || replayed == nil {
		return nil, err
	}
	read, _ := typed[struct {
		ID        string                   `json:"id"`
		Title     string                   `json:"title"`
		Body      string                   `json:"body"`
		Source    cstore.WorkRequestSource `json:"source"`
		CreatedAt float64                  `json:"createdAt"`
		UpdatedAt float64                  `json:"updatedAt"`
		Ticket    *cstore.TicketSnapshot   `json:"ticket"`
	}](replayed)
	return &profiledomain.TemplateRequest{ID: read.ID, Title: read.Title, Body: read.Body, Source: read.Source,
		CreatedAt: read.CreatedAt, UpdatedAt: read.UpdatedAt, Ticket: read.Ticket}, nil
}

// execSignalled is ctx, with its values, ended when the execution is asked to stop: what the runner and a pull
// request task's executor work under.
func execSignalled(ctx context.Context, work *execution) (context.Context, context.CancelFunc) {
	signalled, cancel := context.WithCancel(context.WithoutCancel(ctx))
	stop := context.AfterFunc(work.signal, cancel)
	return signalled, func() {
		stop()
		cancel()
	}
}

// execTrace holds the model calls the runner reported for an execution's rounds until their outcome is
// recorded.
type execTrace struct {
	mu     sync.Mutex
	rounds []runtimeplatform.ModelCallRound
}

func (t *execTrace) report(round runtimeplatform.ModelCallRound) {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.rounds = append(t.rounds, round)
}

func (t *execTrace) take() []runtimeplatform.ModelCallRound {
	t.mu.Lock()
	defer t.mu.Unlock()
	rounds := t.rounds
	t.rounds = nil
	return rounds
}

// execTimer is an execution's allowance timer: it asks the work to stop when its active-time allowance ends.
type execTimer struct {
	r       *Runs
	work    *execution
	mu      sync.Mutex
	timer   *time.Timer
	version int
}

// clear stops the timer; an arming under way arms nothing.
func (t *execTimer) clear() {
	t.mu.Lock()
	defer t.mu.Unlock()
	t.version++
	if t.timer != nil {
		t.timer.Stop()
	}
	t.timer = nil
}

// arm sets the timer at the instant the run's allowance ends, the one the dispatcher judges too, so its grace
// counts from there even when a later step notices it. A long allowance is rechecked in chunks of MaxTimerMS
// without reducing the frozen allowance; a recheck that fails stops the work.
func (t *execTimer) arm(ctx context.Context, run *runRecord) error {
	t.clear()
	t.mu.Lock()
	version := t.version
	t.mu.Unlock()
	deadline, err := t.r.allowanceEnd(ctx, run)
	if err != nil {
		return err
	}
	remaining := deadline - t.r.nowMS()
	t.mu.Lock()
	defer t.mu.Unlock()
	if version != t.version || t.work.aborted() {
		return nil
	}
	delay := math.Max(1, math.Min(MaxTimerMS, remaining))
	t.timer = time.AfterFunc(time.Duration(delay*float64(time.Millisecond)), func() {
		t.mu.Lock()
		if version != t.version || t.work.aborted() {
			t.mu.Unlock()
			return
		}
		t.timer = nil
		t.mu.Unlock()
		if remaining > MaxTimerMS {
			go func() {
				t.clear()
				t.mu.Lock()
				rearmed := t.version
				t.mu.Unlock()
				if err := t.arm(ctx, run); err != nil {
					t.mu.Lock()
					current := t.version
					t.mu.Unlock()
					// arm cleared once more before it failed.
					if current == rearmed+1 {
						t.work.abort(nil)
					}
				}
			}()
			return
		}
		t.work.abort(&Stop{Since: math.Min(deadline, t.r.nowMS())})
	})
	return nil
}

// execute executes the run's rounds until its outcome is recorded. Only the execution the run still waits for
// writes: once its outcome is decided, a late result of its rounds changes nothing of the run.
//
// The termination grace: work asked to stop — cancelled, out of active-time allowance, no longer admitted, or
// its project interrupted — has domain.TerminationGraceMS to end, counted from the recorded cancellation or the
// allowance's end when there is one (the *Stop cause of work.signal) and otherwise from the stop request.
// Work that has not ended by then is recorded as having an unconfirmed end (unknown in termination_unknown): its
// process may still be executing or writing, so it keeps its place and its repository write reservation,
// nothing of it is published, and it can be neither resumed nor replaced until its end is confirmed. Once the
// grace ended, a result the execution still returns writes nothing.
//
// A canonical write lost to contention is never the work's failure: execute answers it (domain.Contended) and
// leaves the run as it stands, for a later step to go on from there — following an execution that was sent to the
// same result, starting one that was not, or publishing a completed change.
func (r *Runs) execute(ctx context.Context, id string, work *execution, step ExecutionStep) error {
	started := r.nowMS()
	initial, err := r.requireRun(ctx, id)
	if err != nil {
		return err
	}
	// The execution segment began when the run was claimed, which may be an earlier step's claim.
	segmentStart := started
	if initial.value.ActiveSince != nil {
		segmentStart = math.Min(segmentStart, *initial.value.ActiveSince)
	}
	if conductor, ok := initial.value.Conductor.Get(); ok {
		segmentStart = math.Min(segmentStart, conductor.Since)
	}
	timer := &execTimer{r: r, work: work}
	if err := timer.arm(ctx, initial); err != nil {
		return err
	}
	var graceMu sync.Mutex
	var cleanup *time.Timer
	graceEnded := make(chan struct{})
	stopWatching := context.AfterFunc(work.signal, func() {
		since := r.nowMS()
		var stop *Stop
		if errors.As(context.Cause(work.signal), &stop) {
			since = stop.Since
		}
		// A stop first judged only after its grace was over — every notice of it was lost, and the next tick judged
		// it — has 30 seconds from that judgement, the deadline the dispatcher handed the work to this conductor by
		// (see JudgeStops), so the work is still stopped rather than marked unconfirmed at once.
		if judged, ok := initial.value.StopJudged.Get(); ok && math.Abs(judged.Stop-since) < 1 &&
			judged.At > since+domain.TerminationGraceMS {
			since = judged.At
		}
		graceMu.Lock()
		defer graceMu.Unlock()
		wait := math.Max(0, since+domain.TerminationGraceMS-r.nowMS())
		cleanup = time.AfterFunc(time.Duration(wait*float64(time.Millisecond)), func() { close(graceEnded) })
	})
	state := &execState{trace: &execTrace{}}
	var detached, endedBefore bool
	var thrown error
	// The run waits for this execution only until its outcome is decided here. Once the grace ends with the end
	// unconfirmed, a write the execution still makes is refused (conflict): not while the end is unconfirmed,
	// nor after it was established and a resumed claim works the run.
	var waitedFor atomic.Bool
	waitedFor.Store(true)
	inner := store.WithinNarrowerStep(ctx, func(context.Context) error { return check(waitedFor.Load(), domain.Conflict) })
	answered := make(chan error, 1)
	go func() { answered <- r.executeRounds(inner, id, work, step, timer, state) }()
	var failure error
	select {
	case failure = <-answered:
	case <-graceEnded:
		failure = fail(domain.OutcomeUnknown)
	}
	waitedFor.Store(false)
	contended := domain.Contended(failure)
	if failure != nil && !contended {
		detached = errors.Is(failure, runtimeplatform.ErrWorkDetached)
		retried := false
		var retry *InfrastructureRetry
		if !detached && errors.As(failure, &retry) {
			if retried, err = r.scheduleRetry(ctx, id, retry); err != nil {
				thrown = err
			}
		}
		if thrown == nil && !retried && !detached {
			thrown = uncontended(ctx, func() (err error) {
				endedBefore, err = r.recordFailedEnd(ctx, id, failure)
				return err
			})
		}
	}
	timer.clear()
	stopWatching()
	graceMu.Lock()
	if cleanup != nil {
		cleanup.Stop()
	}
	graceMu.Unlock()
	// Outcomes record their active time themselves. Running work here is either a later claim's after someone
	// resumed it, or work whose outcome could not be written and is left to a later step or restart recovery.
	if !detached && !contended {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			run, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if Requeued(run.value) || run.value.Status == cstore.RunStatusRunning || run.value.ActiveSince == nil {
				return nil
			}
			now := r.nowMS()
			_, err = r.putRun(ctx, budget.EndedActiveTime(run.object.Clone(), run.value, now).Set("updatedAt", now), run.value.Revision)
			return err
		})
		if err != nil {
			thrown = err
		}
	}
	if thrown != nil {
		return thrown
	}
	// The last round's outcome is recorded by now, accepted, preserved or failed with the run, and so is a pull
	// request task's. A round whose outcome contention left unrecorded is reported by the step that follows it.
	if !contended {
		r.execTraceRounds(ctx, id, state.trace)
	}
	final, err := r.requireRun(ctx, id)
	if err != nil {
		return err
	}
	// A first round this execution recorded is observed by this step, whether the run ended, was requeued
	// meanwhile or the step detached from a later round, so a later step or claim never has to count it.
	firstRecorded := len(initial.value.Attempts) == 0 && len(final.value.Attempts) > 0
	// A detached step leaves the run as its work left it; the next step continues and observes its end.
	if detached || contended {
		if firstRecorded {
			start := segmentStart
			r.observeEnd(final, &start, 0, false, false)
		}
		if contended {
			return failure
		}
		return nil
	}
	ended := !Requeued(final.value) && final.value.Status != cstore.RunStatusRunning
	// The dispatcher recorded the end of this very segment as unconfirmed, and sent its span, while this step
	// still followed the work under its conductor: the step's own end of the segment then sends no second span.
	spannedBefore := false
	if spanned, ok := final.value.SegmentSpanned.Get(); ok && spanned != "" {
		if conductor, ok := initial.value.Conductor.Get(); ok && conductor.ID == spanned {
			spannedBefore = true
		}
	}
	if ended {
		r.logEnd(ctx, final)
	}
	if ended || firstRecorded {
		var start *float64
		if !spannedBefore {
			value := segmentStart
			start = &value
		}
		r.observeEnd(final, start, float64(len(initial.value.Attempts)), ended, ended && !endedBefore)
	}
	// Held work whose hold was released while it was still stopping continues now.
	if ended && final.value.Stage == "held" {
		r.ContinueReleased(ctx, id)
	}
	finished := !Requeued(final.value) && final.value.Status != cstore.RunStatusRunning
	// The next reconciliation pass follows the recorded outcome from the run: tier processing records a
	// re-check and a review, and the landing publishes a CI repair round or leaves it to people. A
	// conflict-resolution round whose follow-up was lost is resolved again by a new round.
	if reviewtier.IsPullTask(final.value.Kind) && r.OnPullTask != nil && finished {
		execObserve(func() error { return r.OnPullTask(ctx, final.value) })
	}
	// The comparison reads every replay's recorded outcome again on its next advance.
	if final.value.Benchmark != nil && r.OnBenchmark != nil && finished {
		execObserve(func() error { return r.OnBenchmark(ctx, final.value) })
	}
	// Work stopped on a conflict, such as a moved branch, keeps its changes as evidence on the run: its fixed
	// inputs no longer match the project, so even a draft would present an outdated basis. The same holds for a
	// round that was not accepted because its admission no longer held, or that crossed its isolation. A
	// benchmark replay never publishes; its outcome is recorded by the comparison it belongs to.
	if publishable(final.value) && !state.unaccepted.Load() {
		return r.publishChange(ctx, id, final)
	}
	return nil
}

// publishable reports whether the run is ended change work with changes of its own to publish.
func publishable(run *cstore.RunsClass) bool {
	return run.Kind == cstore.RunKindChange && len(run.Changes) > 0 && !run.CancelRequested &&
		(run.Status == cstore.RunStatusCompleted || run.Status == cstore.RunStatusFailed) && run.Stage != "conflict" && run.Benchmark == nil
}

// unpublished reports whether the run is a completed change whose publication is still to be made: its step was
// lost, or its writes to contention, before the publication left any outcome. Failed work is never one, since its
// record does not tell whether its last round was accepted.
func unpublished(run *cstore.RunsClass) bool {
	return publishable(run) && run.Status == cstore.RunStatusCompleted && run.ResultID == nil
}

// publishChange publishes the ended change run final, or records why it waits for its publication. While
// contention keeps that from being written, a completed change is left as it is, and the failure answered, for a
// later step to publish (see unpublished); a failed one waits visibly for its publication instead.
func (r *Runs) publishChange(ctx context.Context, id string, final *runRecord) error {
	if r.OnChange == nil {
		return nil
	}
	failure := uncontended(ctx, func() error { return r.OnChange(ctx, final.value) })
	if failure == nil {
		return nil
	}
	if domain.Contended(failure) {
		if final.value.Status == cstore.RunStatusCompleted {
			return failure
		}
		failure = fail(domain.NotReady)
	}
	return uncontended(ctx, func() error { return r.execPublicationRefused(ctx, id, final, failure) })
}

// execObserve calls a follow-up hook whose failure never changes the work it follows.
func execObserve(hook func() error) {
	defer func() { _ = recover() }()
	_ = hook()
}

// execPublicationRefused records a change run whose publication failed as waiting for its publication, with
// the failure's code. A publication past the provider's commit limits wrote nothing; the delivery ended the run
// with why. A publication refused because the branch moved returns a ready request to confirmation against the
// current source instead of leaving it advertised while neither publication nor new work can succeed.
func (r *Runs) execPublicationRefused(ctx context.Context, id string, final *runRecord, failure error) error {
	if sourceport.IsCommitLimitExceeded(failure) {
		return nil
	}
	code := codeOf(failure)
	if code == "" {
		code = domain.InternalError
	}
	branchSHA := ""
	if code == domain.Conflict && final.value.RequestID != nil && *final.value.RequestID != "" {
		if actor, err := r.ctx.User(ctx, final.value.ActorID); err == nil {
			if source, err := r.ctx.CurrentSource(ctx, actor.ID, final.value.ProjectID); err == nil {
				branchSHA = source.BranchSHA
			}
		}
	}
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if _, err := r.putRun(ctx, run.object.Clone().Set("status", string(cstore.AwaitingExternal)).Set("stage", "publication_waiting").
			Set("reason", string(code)).Set("updatedAt", r.nowMS()), run.value.Revision); err != nil {
			return err
		}
		if branchSHA != "" && branchSHA != run.value.SourceSHA {
			request, err := requireEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *run.value.RequestID)
			if err != nil {
				return err
			}
			_, err = requestshandler.RequirePremiseConfirmation(ctx, r.ctx, ticketshandler.Reviews{Ctx: r.ctx}, request.value, run.value.ActorID, branchSHA, nil)
			return err
		}
		return nil
	})
}

// execTraceRounds hands the rounds the runner reported to their agent traces.
func (r *Runs) execTraceRounds(ctx context.Context, id string, trace *execTrace) {
	rounds := trace.take()
	if len(rounds) > 0 {
		r.traceRounds(ctx, id, &rounds)
	}
}

// execState is what an execution's rounds tell the execution that waits for them.
type execState struct {
	trace *execTrace
	// unaccepted: a round whose admission or source no longer held when the model returned, or that crossed its
	// isolation, stays failure evidence only and is never published.
	unaccepted atomic.Bool
}

// assertCurrentSource fails with conflict when the branch moved away from the source version the run was
// admitted with, and returns a ready request to confirmation against the current source first. A review judges
// what it was given and a benchmark replay works from its case's historical source.
func (r *Runs) assertCurrentSource(ctx context.Context, run *runRecord) error {
	if run.value.Kind == cstore.RunKindReview || run.value.Benchmark != nil {
		return nil
	}
	actor, err := r.ctx.User(ctx, run.value.ActorID)
	if err != nil {
		return err
	}
	latest, err := r.ctx.CurrentSource(ctx, actor.ID, run.value.ProjectID)
	if err != nil {
		return err
	}
	if latest.BranchSHA == run.value.SourceSHA {
		return nil
	}
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			request, err := requireEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *run.value.RequestID)
			if err != nil {
				return err
			}
			_, err = requestshandler.RequirePremiseConfirmation(ctx, r.ctx, ticketshandler.Reviews{Ctx: r.ctx}, request.value, run.value.ActorID, latest.BranchSHA, nil)
			return err
		})
		if err != nil {
			return err
		}
	}
	return fail(domain.Conflict)
}

// execWorkflowRun fails with code unless the run is workflow work, not a pull request task.
func execWorkflowRun(run *runRecord, code domain.Code) error {
	return check(reviewtier.IsWorkflowRun(run.value.Kind), code)
}

// executeRounds is one execution's work: the run's admission and source checks, its snapshot and readiness, and
// its rounds, each admitted again, until the run is no longer running or its result is not a change round.
func (r *Runs) executeRounds(ctx context.Context, id string, work *execution, step ExecutionStep, timer *execTimer, state *execState) error {
	resuming := step.Resuming
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return err
	}
	// A followed round's execution is already running: it is followed to its result whatever happens, and that
	// result is judged against admission and the source version before it is accepted.
	if !resuming {
		if err := r.checkAdmission(ctx, run, false); err != nil {
			return err
		}
	}
	if reviewtier.IsPullTask(run.value.Kind) {
		return r.executePullTask(ctx, id, work, timer.arm, timer.clear, step, state.trace.report)
	}
	if err := execWorkflowRun(run, domain.InvalidInput); err != nil {
		return err
	}
	project, err := requireEntry[cstore.Project](ctx, r.ctx, "projects", run.value.ProjectID)
	if err != nil {
		return err
	}
	if !resuming {
		if err := r.assertCurrentSource(ctx, run); err != nil {
			return err
		}
	}
	credential, err := r.ctx.Store.Secret(ctx, project.value.ID, project.value.Connection.CredentialID)
	if err != nil {
		return err
	}
	read, err := r.runSnapshot(ctx, project.value, platform.SourceCredential(credential), run.value.SourceSHA, resuming)
	if err != nil {
		// A followed round keeps running whatever this read answers: a provider that does not answer now leaves
		// it to the next step, which reads again, rather than ending a run whose work is still going.
		if resuming && followedSourceUnavailable(err) {
			return runtimeplatform.ErrWorkDetached
		}
		return err
	}
	snapshot := *read
	snapshot.Files = slices.Clone(read.Files)
	redact, err := r.ctx.Store.Redactor(ctx, project.value.ID)
	if err != nil {
		return err
	}
	for i := range snapshot.Files {
		file := &snapshot.Files[i]
		if file.Content != nil && *file.Content != "" && redact(*file.Content) != *file.Content {
			reason := platform.ExcludedContentReason
			file.Content, file.Reason = nil, &reason
		}
	}
	if err := r.assertWorkReady(ctx, run, project.value, &snapshot); err != nil {
		return err
	}
	if run.value.Kind == cstore.RunKindBaseline && (run.value.ResultID == nil || *run.value.ResultID == "") {
		if err := r.execBaselinePlaceholder(ctx, id, run, &snapshot); err != nil {
			return err
		}
	}
	repair := false
	// The first round of a run followed after a restart already began: it is neither admitted nor counted again.
	following := resuming
	// Every round is admitted again: current authority and basis, a ready request for code work that no newer
	// input revision replaced, the admitted source version (the first round's was checked above) and a round
	// left in the allowance.
	for {
		if run, err = r.requireRun(ctx, id); err != nil {
			return err
		}
		if err := execWorkflowRun(run, domain.InvalidInput); err != nil {
			return err
		}
		// A plan, a re-plan and every build start further work, which a newer input revision of the request
		// stops before any code is written on the replaced one; an evaluation finishes the admitted build.
		if !following {
			if err := r.checkAdmission(ctx, run, false); err != nil {
				return err
			}
			// While the installation's runs recorded its daily token cap within the window, no further plan,
			// build or evaluation starts: the work waits with what it did for the window to fall.
			reached, err := r.windowTokensReached(ctx)
			if err != nil {
				return err
			}
			if reached {
				return &InfrastructureRetry{Code: string(domain.BudgetExhausted), ActiveMS: budget.EndedActiveMS(run.value, r.nowMS()),
					Rounds: run.value.Rounds, Window: true}
			}
		}
		if repair {
			if err := r.assertCurrentSource(ctx, run); err != nil {
				return err
			}
		}
		repair = true
		// A followed execution is reached even when the work was stopped meanwhile, so that it is cancelled
		// rather than left running unwatched.
		if err := check(!work.aborted() || (following && step.Attach != ""), domain.Cancelled); err != nil {
			return err
		}
		done, err := r.executeRound(ctx, id, run, work, step, timer, state, project, &snapshot, &following)
		if err != nil || done {
			return err
		}
	}
}

// execBaselinePlaceholder records a baseline run's incomplete candidate before its analysis: the complete file
// list of its source, each file waiting for its result (or excluded, with why).
func (r *Runs) execBaselinePlaceholder(ctx context.Context, id string, run *runRecord, snapshot *rt.RuntimeSnapshot) error {
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		entity, err := r.ctx.Entity(run.value.ProjectID, "")
		if err != nil {
			return err
		}
		coverage := make([]any, len(snapshot.Files))
		for i, file := range snapshot.Files {
			status, reason := "unknown", any(unwaitedCoverageReason)
			if file.Reason != nil {
				reason = *file.Reason
				if *file.Reason != "" {
					status = "excluded"
				}
			}
			coverage[i] = jsjson.Obj("path", file.Path, "digest", file.Digest, "status", status, "reason", reason)
		}
		baseline := entity.Object().Set("sourceSha", run.value.SourceSHA).Set("adoptedSha", nil).Set("status", "incomplete").
			Set("coverage", coverage).Set("changes", []any{}).Set("conflicts", []any{}).Set("summary", unwaitedBaselineSummary).
			Set("toolVersion", "unknown").Set("runId", id).Set("ontologyId", nil).Set("pullId", nil).Set("adoptedBy", nil)
		stored, err := putEntry[cstore.Baseline](ctx, r.ctx, "baselines", baseline, 0)
		if err != nil {
			return err
		}
		_, err = r.putRun(ctx, current.object.Clone().Set("resultId", stored.value.ID), current.value.Revision)
		return err
	})
}

// executeRound is one round of the run: its phase's instructions and input, the runner's execution and the
// acceptance of its result. done is true once the execution ends.
func (r *Runs) executeRound(ctx context.Context, id string, run *runRecord, work *execution, step ExecutionStep, timer *execTimer,
	state *execState, project *entry[cstore.Project], snapshot *rt.RuntimeSnapshot, following *bool) (done bool, err error) {
	// A change run repeats plan → build → evaluate. Only a build is a round: a plan or an evaluation uses active
	// time but no round, and the phase recorded on the run is the one its followed execution belongs to.
	phase := ""
	if run.value.Kind == cstore.RunKindChange {
		phase = string(cstore.RunPhasePlanning)
		if run.value.Phase != nil {
			phase = string(*run.value.Phase)
		}
	}
	// An improvement request's evaluation is the benchmark comparison of the definition it built: the run waits
	// for it, as for external CI, and its verdict continues the run.
	if phase == string(cstore.RunPhaseEvaluating) && run.value.Improvement != nil {
		if r.OnImprovementEvaluation == nil {
			return true, fail(domain.NotReady)
		}
		return true, r.OnImprovementEvaluation(ctx, run.value.ID)
	}
	building := phase == string(cstore.Building)
	phaseStage := func(kind cstore.RunKind) string {
		if phase != "" && !building {
			return phase
		}
		return string(kind)
	}
	attached := *following && step.Attach != ""
	_, usedRounds, err := r.usage(ctx, run)
	if err != nil {
		return true, err
	}
	earlierRounds := usedRounds
	if *following && building {
		earlierRounds--
	}
	limits := budget.RunBudget(run.value).Limits
	if err := check(!building || earlierRounds < limits.Rounds, domain.BudgetExhausted); err != nil {
		return true, err
	}
	// What the round begins with: an infrastructure failure before its work starts gives back the round and
	// the active time it used. A followed round already counted itself and began its active period when its
	// execution started, so a lost execution gives both back as well.
	beforeActive, beforeRounds := run.value.ActiveMS, run.value.Rounds
	if attached {
		if building {
			beforeRounds--
		}
	} else if run.value.ActiveSince != nil {
		beforeActive += math.Max(0, r.nowMS()-*run.value.ActiveSince)
	}
	request, err := r.execRequest(ctx, run)
	if err != nil {
		return true, err
	}
	// Work instructions from the repository's factory definition body are a strict template over the request's
	// ticket and the attempt; an administrator's own instructions are plain text. A benchmark replay renders its
	// case's request, as fixed for the case. A template renders before the round begins, so a template error
	// ends the run without starting Codex or consuming a round.
	var template *profiledomain.TemplateRequest
	if request != nil {
		template = execTemplateRequest(request.value)
	} else if template, err = r.execReplayedTemplate(ctx, run); err != nil {
		return true, err
	}
	harness, err := profiledomain.WorkInstructions(*run.value, template, int(earlierRounds))
	if err != nil {
		return true, err
	}
	err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		rounds := current.value.Rounds
		if building && !*following {
			rounds++
		}
		object := current.object.Clone().Set("stage", phaseStage(run.value.Kind)).Set("rounds", rounds)
		// A change run's phase begins with its execution; one a later step follows began earlier.
		if phase != "" && !attached {
			object.Set("phaseSince", r.nowMS())
		}
		_, err = r.putRun(ctx, object.Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil {
		return true, err
	}
	if run, err = r.requireRun(ctx, id); err != nil {
		return true, err
	}
	if err := execWorkflowRun(run, domain.InvalidInput); err != nil {
		return true, err
	}
	input, err := r.execInput(ctx, run, project, snapshot, request, harness, phase)
	if err != nil {
		return true, err
	}
	deferredRound, waited := false, false
	lifecycle := &runtimeplatform.Lifecycle{ModelCalls: state.trace.report, Detach: step.Detach, Glance: step.Glance,
		Sending: r.awaitsExecution(id), Tokens: func(ctx context.Context) (*float64, error) { return r.tokensLeft(ctx, id) }}
	// The first round of a later step follows the execution its earlier step started.
	if attached {
		lifecycle.Attach = step.Attach
	}
	// The runner has no free worker yet. The run is parked as queued in stage worker_waiting: its active time
	// stops, the round it was about to start is handed back until it really starts, and it keeps its place and
	// repository write reservation so it can start without a new claim.
	lifecycle.Waiting = func(context.Context) error {
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := r.checkAdmission(ctx, current, false); err != nil {
				return err
			}
			if err := check(current.value.Status == cstore.RunStatusRunning, domain.Conflict); err != nil {
				return err
			}
			deferredRound = building
			rounds := current.value.Rounds
			if deferredRound {
				rounds--
			}
			now := r.nowMS()
			_, err = r.putRun(ctx, budget.EndedActiveTime(current.object.Clone(), current.value, now).Set("status", string(cstore.RunStatusQueued)).
				Set("stage", "worker_waiting").Set("rounds", rounds).Set("updatedAt", now), current.value.Revision)
			return err
		})
		if err != nil {
			return err
		}
		waited = true
		timer.clear()
		return nil
	}
	// The runner is about to start the model. Stop conditions come first: current admission, the admitted source
	// version and cancellation are checked before anything is taken back, so a model that never starts is
	// charged neither a round nor active time. Then one transaction checks admission again and, after a wait,
	// requires that the run is still the parked one and takes back running state, active time and the deferred
	// round within the allowance. Work that never waited must still be running. The remaining allowance is
	// returned to the runner.
	lifecycle.Started = func(_ context.Context, workID string) (float64, error) {
		observed, err := r.requireRun(ctx, id)
		if err != nil {
			return 0, err
		}
		if err := r.checkAdmission(ctx, observed, false); err != nil {
			return 0, err
		}
		if err := r.assertCurrentSource(ctx, observed); err != nil {
			return 0, err
		}
		if err := check(!work.aborted(), domain.Cancelled); err != nil {
			return 0, err
		}
		var current *runRecord
		err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := r.checkAdmission(ctx, latest, false); err != nil {
				return err
			}
			if !waited {
				if err := check(latest.value.Status == cstore.RunStatusRunning, domain.Conflict); err != nil {
					return err
				}
				current = latest
				if workID != "" {
					current, err = r.putRun(ctx, latest.object.Clone().Set("workId", workID).Set("updatedAt", r.nowMS()), latest.value.Revision)
				}
				return err
			}
			if err := check(latest.value.Status == cstore.RunStatusQueued && latest.value.Stage == "worker_waiting", domain.Conflict); err != nil {
				return err
			}
			if deferredRound {
				_, rounds, err := r.usage(ctx, latest)
				if err != nil {
					return err
				}
				if err := check(rounds < budget.RunBudget(latest.value).Limits.Rounds, domain.BudgetExhausted); err != nil {
					return err
				}
			}
			rounds := latest.value.Rounds
			if deferredRound {
				rounds++
			}
			now := r.nowMS()
			object := latest.object.Clone().Set("status", string(cstore.RunStatusRunning)).Set("stage", phaseStage(latest.value.Kind)).
				Set("activeSince", now).Set("rounds", rounds)
			if workID != "" {
				object.Set("workId", workID)
			}
			current, err = r.putRun(ctx, object.Set("updatedAt", now), latest.value.Revision)
			return err
		})
		if err != nil {
			return 0, err
		}
		waited = false
		if err := check(!work.aborted(), domain.Cancelled); err != nil {
			return 0, err
		}
		if err := execWorkflowRun(current, domain.Conflict); err != nil {
			return 0, err
		}
		input.Set("run", RunnerRun(current.object, harness))
		if err := timer.arm(ctx, current); err != nil {
			return 0, err
		}
		activeMS, _, err := r.usage(ctx, current)
		if err != nil {
			return 0, err
		}
		return budget.RunBudget(current.value).Limits.ActiveMS - activeMS, nil
	}
	signalled, stop := execSignalled(ctx, work)
	performed, err := r.ctx.Runner.Perform(signalled, input, lifecycle)
	stop()
	if err != nil {
		// The runner confirms the work never started: it is retried later instead of failing.
		var infrastructure *runtimeplatform.InfrastructureFailure
		if runtimeplatform.IsInfrastructureFailure(err) && !work.aborted() && errors.As(err, &infrastructure) {
			return true, &InfrastructureRetry{Code: string(infrastructure.Code), ActiveMS: beforeActive, Rounds: beforeRounds}
		}
		return true, err
	}
	*following = false
	result := r.execResult(performed)
	return r.execAccept(ctx, id, run, work, state, snapshot, result, phase, building)
}

// execAccept records a round's result: preserved, refused or accepted as its kind's candidate. done is true
// once the execution ends.
func (r *Runs) execAccept(ctx context.Context, id string, run *runRecord, work *execution, state *execState, snapshot *rt.RuntimeSnapshot,
	result *jsjson.Object, phase string, building bool) (bool, error) {
	// A dispatch that reached the work resets the count of consecutive infrastructure failures.
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if !jsjson.Truthy(member(current.object, "retry")) {
			return nil
		}
		_, err = r.putRun(ctx, current.object.Clone().Set("retry", nil).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil {
		return true, err
	}
	latest, err := r.requireRun(ctx, id)
	if err != nil {
		return true, err
	}
	activeMS, _, err := r.usage(ctx, latest)
	if err != nil {
		return true, err
	}
	exhausted := activeMS >= budget.RunBudget(run.value).Limits.ActiveMS
	current, err := r.requireRun(ctx, id)
	if err != nil {
		return true, err
	}
	violated := member(result, "isolationViolated") == true
	if member(result, "interrupted") == true || work.aborted() || exhausted || current.value.CancelRequested {
		candidateKind := textOf(field(result, "candidate", "kind"))
		switch {
		case phase != "" && !building:
			// A plan or an evaluation that crossed its isolation stops the run for manual review; otherwise an
			// interrupted plan or evaluation leaves nothing to keep, as the build it follows is the checkpoint.
			if violated {
				stopped, err := r.stopPhase(ctx, id, result)
				if err != nil {
					return true, err
				}
				if stopped {
					state.unaccepted.Store(true)
					return true, nil
				}
			}
			// Its tokens were spent all the same.
			if err := r.phaseUsage(ctx, id, result); err != nil {
				return true, err
			}
		case candidateKind == string(cstore.RunKindChange):
			// A round that crossed its isolation is never delivered, not even as a draft. A partial round that
			// widened the scope waits for decision confirmation instead of failing; one that crossed its isolation
			// stops for manual review.
			if violated {
				state.unaccepted.Store(true)
			}
			note := InterruptedRound
			if violated {
				note = IsolationRound
			}
			waits, err := r.preserveRound(ctx, id, result, snapshot, note, true)
			if err != nil {
				return true, err
			}
			if waits {
				return true, nil
			}
		case candidateKind == string(cstore.RunKindBaseline) || candidateKind == string(cstore.RunKindOntology) ||
			candidateKind == string(cstore.RunKindReview):
			candidate, ok := execCandidate(member(result, "candidate"))
			if !ok {
				return true, errMalformedCandidate
			}
			if err := r.Candidates.Accept(ctx, id, candidate, result, *snapshot, true); err != nil {
				return true, err
			}
		}
		code := domain.ToolUnavailable
		if exhausted {
			code = domain.BudgetExhausted
		} else if work.aborted() {
			code = domain.Cancelled
		}
		return true, fail(code)
	}
	if err := check(!work.aborted(), domain.Cancelled); err != nil {
		return true, err
	}
	if run.value.Kind == cstore.RunKindChange {
		// The round is accepted only while its admission and source version still hold; otherwise its changes
		// and checks stay on the run as evidence and the work stops.
		refused := func() error {
			latest, err := r.requireRun(ctx, id)
			if err != nil {
				return err
			}
			if err := r.checkAdmission(ctx, latest, true); err != nil {
				return err
			}
			if latest, err = r.requireRun(ctx, id); err != nil {
				return err
			}
			return r.assertCurrentSource(ctx, latest)
		}()
		if domain.Contended(refused) {
			return true, refused
		}
		if refused != nil {
			// A build keeps its changes and checks as evidence; a plan or an evaluation has none of its own.
			if building {
				if _, err := r.preserveRound(ctx, id, result, snapshot, UnacceptedRound, false); err != nil {
					return true, err
				}
			}
			state.unaccepted.Store(true)
			return true, refused
		}
	} else {
		latest, err := r.requireRun(ctx, id)
		if err != nil {
			return true, err
		}
		if err := r.checkAdmission(ctx, latest, true); err != nil {
			return true, err
		}
	}
	candidate, valid := execCandidate(member(result, "candidate"))
	// A ticket request's analysis is its ticket's review: an answer that does not read as one is a malformed
	// model answer, never a verdict, and is tried again within the request's limits.
	if run.value.Kind == cstore.RunKindAnalysis && run.value.RequestID != nil && *run.value.RequestID != "" && !valid {
		request, err := requireEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *run.value.RequestID)
		if err != nil {
			return true, err
		}
		if ticketshandler.NeedsTicketReview(r.ctx, request.value) {
			return true, &domain.ModelOutputRejected{}
		}
	}
	if !valid {
		return true, errMalformedCandidate
	}
	kind := textOf(member(candidate, "kind"))
	if err := check(kind == string(run.value.Kind), domain.InvalidInput); err != nil {
		return true, err
	}
	switch phase {
	case string(cstore.RunPhasePlanning):
		err = r.Candidates.AcceptPlan(ctx, id, result)
	case string(cstore.RunPhaseEvaluating):
		err = r.Candidates.AcceptEvaluation(ctx, id, result, *snapshot)
	default:
		err = r.Candidates.Accept(ctx, id, candidate, result, *snapshot, false)
	}
	if err != nil {
		return true, err
	}
	r.execTraceRounds(ctx, id, state.trace)
	after, err := r.requireRun(ctx, id)
	if err != nil {
		return true, err
	}
	return kind != string(cstore.RunKindChange) || after.value.Status != cstore.RunStatusRunning, nil
}

// execInput is the round's work input as the runner receives it, in the TypeScript server's key order: the run
// (see RunnerRun), an evaluation's fixed probes, a change run's phase with its plan, feedback and rejection, the
// remaining allowance, the project without its connection, the snapshot, the request, a ticket request
// analysis's fixed review, the analysis, a review's evidence and guidance, the decisions, the adopted model,
// an ontology run's previous adoption, the previous round's failure and repair evidence, the previous
// baseline, a baseline's factory verification and an analysis's provider limits.
func (r *Runs) execInput(ctx context.Context, run *runRecord, project *entry[cstore.Project], snapshot *rt.RuntimeSnapshot,
	request *entry[cstore.WorkRequest], harness, phase string) (*jsjson.Object, error) {
	var ontology *entry[cstore.Ontology]
	var err error
	if run.value.OntologyID != nil && *run.value.OntologyID != "" {
		if ontology, err = getEntry[cstore.Ontology](ctx, r.ctx, "ontologies", *run.value.OntologyID); err != nil {
			return nil, err
		}
	}
	var previousOntology *requestshandler.Ontology
	if run.value.Kind == cstore.RunKindOntology {
		if previousOntology, err = requestshandler.LatestAdoption(ctx, r.ctx.Store, project.value.ID); err != nil {
			return nil, err
		}
	}
	safeProject := project.object.Clone()
	safeProject.Delete("connection")
	activeMS, _, err := r.usage(ctx, run)
	if err != nil {
		return nil, err
	}
	remainingMS := budget.RunBudget(run.value).Limits.ActiveMS - activeMS
	ids := run.value.DecisionIDS
	if run.value.Kind == cstore.RunKindChange {
		ids = make([]string, len(run.value.DecisionRevisions))
		for i, frozen := range run.value.DecisionRevisions {
			ids[i] = frozen.ID
		}
	}
	decisions := []any{}
	for _, decisionID := range ids {
		decision, err := requireEntry[cstore.Decision](ctx, r.ctx, "decisions", decisionID)
		if err != nil {
			return nil, err
		}
		object := jsjson.NewObject()
		for _, key := range []string{"title", "body", "verification", "scope", "originalRequest", "requiredScenarios",
			"owningContracts", "adoptionPrerequisites"} {
			object.Set(key, member(decision.object, key))
		}
		decisions = append(decisions, object)
	}
	// A baseline verifies its commit's factory definition, or the draft it fixed when the commit has none.
	verification, err := profilehandler.FactoryVerificationPlan(ctx, r.ctx.Store, run.value, *snapshot)
	if err != nil {
		return nil, err
	}
	input := evaluationInput(jsjson.Obj("run", RunnerRun(run.object, harness)), run.object, phase)
	if phase != "" {
		building := phase == string(cstore.Building)
		name := "evaluate"
		followed := any(nil)
		switch {
		case phase == string(cstore.RunPhasePlanning):
			name, followed = "plan", "replan"
		case building:
			name, followed = "build", "rebuild"
		}
		plan := any(nil)
		if plans := items(member(run.object, "plans")); len(plans) > 0 {
			plan = orNull(plans[len(plans)-1])
		}
		// The evaluator's own feedback goes only to the phase it led to: a re-plan's to the next plan, a
		// re-build's to the next build. It is a claim, never failure evidence.
		feedback := any(nil)
		if evaluation := member(run.object, "evaluation"); jsjson.Truthy(evaluation) && field(evaluation, "followed") == followed {
			feedback = field(evaluation, "verdict", "feedback")
		}
		input.Set("phase", name).Set("plan", plan).Set("evaluationFeedback", feedback)
		if phase == string(cstore.RunPhasePlanning) {
			input.Set("planRejection", orNull(member(run.object, "planRejection")))
		}
	}
	var requested any
	if fixed := member(run.object, "requestSnapshot"); jsjson.Truthy(fixed) {
		requested = jsjson.Obj("title", field(fixed, "title"), "body", field(fixed, "body"))
	} else if request != nil {
		requested = jsjson.Obj("title", member(request.object, "title"), "body", member(request.object, "body"))
	}
	input.Set("remainingMs", remainingMS).Set("project", safeProject).Set("snapshot", jsonValue(snapshot)).Set("request", requested)
	if run.value.Kind == cstore.RunKindAnalysis && request != nil && ticketshandler.NeedsTicketReview(r.ctx, request.value) {
		fixed, err := r.execFixedTicketReview(ctx, request.value)
		if err != nil {
			return nil, err
		}
		input.Set("ticketReview", jsjson.Obj("fixed", fixed))
	}
	analysis := member(run.object, "analysisSnapshot")
	if nullish(analysis) && request != nil {
		analysis = member(request.object, "analysis")
	}
	input.Set("analysis", orNull(analysis))
	if run.value.Kind == cstore.RunKindReview && jsjson.Truthy(member(run.object, "reviewSnapshot")) {
		input.Set("review", member(run.object, "reviewSnapshot"))
	}
	if guidance := member(run.object, "reviewGuidanceSnapshot"); jsjson.Truthy(guidance) {
		input.Set("reviewGuidance", guidance)
	}
	var model any
	if ontology != nil && ontology.value.Status == cstore.OntologyStatusAdopted {
		model = jsjson.Obj("concepts", member(ontology.object, "concepts"), "relations", member(ontology.object, "relations"),
			"turtle", member(ontology.object, "turtle"), "businessModel", member(ontology.object, "businessModel"))
	}
	input.Set("decisions", decisions).Set("ontology", model)
	if run.value.Redraft != nil {
		// A decision approved, revised or returned again since the redraft was admitted needs no redraft of it.
		returned, err := requireEntry[cstore.Decision](ctx, r.ctx, "decisions", run.value.Redraft.DecisionID)
		if err != nil {
			return nil, err
		}
		if err := check(requestshandler.Redrafts(run.value, returned.value) && returned.value.Scope != nil, domain.Conflict); err != nil {
			return nil, err
		}
		input.Set("returnedDecision", jsjson.Obj("ownerPath", returned.value.Scope.Owner.Path,
			"action", string(returned.value.Opinion.Action), "opinion", returned.value.Opinion.Body))
	}
	if run.value.Kind == cstore.RunKindOntology {
		var previous any
		if previousOntology != nil {
			o := previousOntology.Object
			previous = jsjson.Obj("id", member(o, "id"), "sourceSha", member(o, "sourceSha"), "concepts", member(o, "concepts"),
				"relations", member(o, "relations"), "turtle", member(o, "turtle"), "businessModel", member(o, "businessModel"))
		}
		input.Set("previousOntology", previous)
	}
	attempts := items(member(run.object, "attempts"))
	var previousFailure, evidence any
	if len(attempts) > 0 {
		last := attempts[len(attempts)-1]
		previousFailure = orNull(field(last, "summary"))
		evidence = domain.RepairEvidence(last, runStallLimit(run.value))
	}
	input.Set("previousFailure", previousFailure).Set("repairEvidence", evidence)
	var previousBaseline any
	if run.value.Kind == cstore.RunKindBaseline {
		if previousBaseline, err = r.previousBaseline(ctx, run); err != nil {
			return nil, err
		}
	}
	input.Set("previousBaseline", orNull(previousBaseline))
	if verification != nil && verification.Kind == profilehandler.Verify {
		input.Set("factoryVerification", verification.InputObject())
	}
	// The analysis splits a change past the connected provider's commit limits into subtasks.
	if run.value.Kind == cstore.RunKindAnalysis {
		input.Set("providerLimits", providerLimits(project.value.Connection.Provider))
	}
	return input, nil
}

// evaluationInput is a round's work input with what only an evaluation receives of the run: its fixed probes and
// its fixed UI tests, each when the run has any. A plan and a build never receive them.
func evaluationInput(input, run *jsjson.Object, phase string) *jsjson.Object {
	if phase != string(cstore.RunPhaseEvaluating) {
		return input
	}
	for _, key := range []string{"evaluationProbes", "evaluationUiTests"} {
		if len(items(member(run, key))) > 0 {
			input.Set(key, member(run, key))
		}
	}
	return input
}

// execFixedTicketReview is the items and scenarios of the passed review a ticket request's content already
// has, as its record keeps them; null when the analysis reviews the content (see
// ticketshandler.FixedTicketReview).
func (r *Runs) execFixedTicketReview(ctx context.Context, request *cstore.WorkRequest) (any, error) {
	review, err := ticketshandler.PassedTicketReview(ctx, r.ctx, request)
	if err != nil || review == nil {
		return nil, err
	}
	stored, err := requireEntry[cstore.TicketReview](ctx, r.ctx, "ticketReviews", review.ID)
	if err != nil {
		return nil, err
	}
	return jsjson.Obj("items", member(stored.object, "items"), "scenarios", member(stored.object, "scenarios")), nil
}

// providerLimits are the provider's commit limits as the work's analysis receives them: commitFiles, or null for
// a provider without a file limit per commit (see sourceproviders.CommitLimits).
func providerLimits(provider cstore.Provider) any {
	if limits := sourceproviders.CommitLimits(provider); limits != nil {
		return jsjson.Obj("commitFiles", float64(limits.CommitFiles))
	}
	return nil
}
