package runshandler

import (
	"context"
	"math"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	factoryops "github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The judgements held answers: the work waits, or a claim ends it as cancelled; "" when neither.
const (
	heldWait   = "wait"
	heldCancel = "cancel"
)

// Tick is one scheduling pass. Work this process executes is checked first: work cancelled and resumed
// elsewhere, or no longer admitted by current authority, request, project, basis or allowance, is asked to stop
// and gets its termination grace (the model call in progress keeps its input). Queued work then starts in its
// ticket's priority order (oldest first among equals) while the installation has a free place and its runs
// recorded fewer tokens within the last 24 hours than its daily token cap, its project stays
// under its own concurrency and the limit of its ticket's state, a code change only while no other code change of
// the same logical change holds its write reservation, and never two executions of one allowance at once. Work
// waiting for an infrastructure retry starts once it is due, and work of a held request does not start. Queued
// work that was cancelled, or whose project is not active, ends as cancelled; work that fails its admission check
// ends with that reason without starting; queued analysis keeps waiting, without failing, while its baseline's
// model re-evaluation is pending. Starting marks the work running, starts its active time and fixes the
// operational settings of its executions; rounds are counted when each round begins.
func (r *Runs) Tick(ctx context.Context) error {
	if failure := r.failed(); failure != nil {
		return failure
	}
	if r.isStopping() {
		return nil
	}
	if err := reviewhandler.SyncReviewTargets(ctx, r.ctx, nil); err != nil {
		return err
	}
	for _, running := range r.runningNow() {
		run, err := r.getRun(ctx, running.id)
		if err == nil && run != nil {
			r.stopUnadmitted(ctx, run, running.work)
		} else {
			running.work.abort(&Stop{Since: r.nowMS()})
		}
	}
	return r.claimQueued(ctx, func(_ context.Context, claimed *runRecord) error {
		r.Spawn(claimed.value.ID, ExecutionStep{})
		return nil
	}, false, nil, nil)
}

// windowTokensReached reports whether the installation's runs recorded its daily token cap within the window
// (see budget.WindowTokens).
func (r *Runs) windowTokensReached(ctx context.Context) (bool, error) {
	all, err := r.listRuns(ctx, nil)
	if err != nil {
		return false, err
	}
	return budget.WindowTokens(runValues(all), r.nowMS(), platform.DailyTokenWindowMS) >= r.ctx.DailyTokenLimit, nil
}

// dispatchQueued is waiting work as the claim orders it, with its run as read.
type dispatchQueued struct {
	work runsdomain.QueuedWork
	run  *runRecord
}

// claimQueued claims queued work in admission order while the installation has a free place (see Tick). Each
// claimed run is handed to claimedBy. With conducted, the claim also records a new conductor for the run, which
// then advances it step by step; work that already has its own conductor is left to it, but for only, the retry
// of the conductor that claims it again. With picks, work that would take a free place now — its holds, its
// repository's writer, its project's limits and what the claim's own transaction refuses judged first — is
// claimed as picks answers: at once, or it keeps that place unchanged while its ticket is read, so no work after
// it in the order takes the place meanwhile, or it keeps none.
func (r *Runs) claimQueued(ctx context.Context, claimedBy func(ctx context.Context, claimed *runRecord) error, conducted bool,
	only *runRecord, picks func(ctx context.Context, run *cstore.RunsClass) (ClaimPick, error)) error {
	all, err := r.listRuns(ctx, nil)
	if err != nil {
		return err
	}
	var occupied []*runRecord
	for _, run := range all {
		if OccupiesSlot(run.value) {
			occupied = append(occupied, run)
		}
	}
	available := r.ctx.Concurrency - len(occupied)
	if available <= 0 {
		return nil
	}
	// While the installation's runs recorded its daily token cap within the window, nothing new starts — no
	// queued work, no due retry — and the work already running goes on; the first pass below the cap claims
	// again.
	if budget.WindowTokens(runValues(all), r.nowMS(), platform.DailyTokenWindowMS) >= r.ctx.DailyTokenLimit {
		return nil
	}
	// One writer per logical change of a repository: other changes work on their own branches at once. A
	// project's repository never changes, so it is read once per pass.
	repositories := map[string]string{}
	writer := func(ctx context.Context, run *runRecord) (string, error) {
		repository, ok := repositories[run.value.ProjectID]
		if !ok {
			raw, err := r.ctx.Store.Require(ctx, "projects", run.value.ProjectID)
			if err != nil {
				return "", err
			}
			project, err := decode[cstore.Project]("projects", raw)
			if err != nil {
				return "", err
			}
			repository = project.Connection.RepositoryID
			repositories[run.value.ProjectID] = repository
		}
		return repository + ":" + run.value.LogicalKey, nil
	}
	writing := map[string]bool{}
	for _, run := range occupied {
		if run.value.Kind == cstore.RunKindChange {
			key, err := writer(ctx, run)
			if err != nil {
				return err
			}
			writing[key] = true
		}
	}
	// Requests and operational settings are read once per pass; the claim below reads the request again.
	requests := map[string]*cstore.WorkRequest{}
	requestOf := func(ctx context.Context, run *runRecord, fresh bool) (*cstore.WorkRequest, error) {
		if run.value.RequestID == nil || *run.value.RequestID == "" {
			return nil, nil
		}
		id := *run.value.RequestID
		if request, ok := requests[id]; ok && !fresh {
			return request, nil
		}
		var request *cstore.WorkRequest
		raw, err := r.ctx.Store.Get(ctx, "requests", id)
		if err != nil {
			return nil, err
		}
		if raw != nil {
			if request, err = decode[cstore.WorkRequest]("requests", raw); err != nil {
				return nil, err
			}
		}
		requests[id] = request
		return request, nil
	}
	// waiting reports whether the run's request is held, or its recorded ticket is outside the selection.
	waiting := func(ctx context.Context, run *runRecord, fresh bool) (bool, error) {
		request, err := requestOf(ctx, run, fresh)
		if err != nil || request == nil {
			return false, err
		}
		return ticketshandler.WaitsForTicket(ctx, r.ctx.Store, request)
	}
	operations := map[string]factoryops.EffectiveOperations{}
	operationsOf := func(ctx context.Context, projectID string) (factoryops.EffectiveOperations, error) {
		if settings, ok := operations[projectID]; ok {
			return settings, nil
		}
		settings, err := projectshandler.ProjectOperations(ctx, r.ctx, projectID)
		if err != nil {
			return factoryops.EffectiveOperations{}, err
		}
		operations[projectID] = settings
		return settings, nil
	}
	stateOf := func(ctx context.Context, run *runRecord, fresh bool) (*string, error) {
		request, err := requestOf(ctx, run, fresh)
		if err != nil || request == nil {
			return nil, err
		}
		ticket, ok := request.Ticket.Get()
		if !ok || ticket.State == nil || *ticket.State == "" {
			return nil, nil
		}
		state := domain.NormalizeName(*ticket.State)
		return &state, nil
	}
	// capped reports whether the project's operational settings leave no place for run among live work: its own
	// concurrency, or the limit of its ticket's current state, counted by the state of each running ticket. fresh
	// reads every ticket state again, as the claim's own transaction must.
	capped := func(ctx context.Context, run *runRecord, live []*runRecord, fresh bool) (bool, error) {
		settings, err := operationsOf(ctx, run.value.ProjectID)
		if err != nil {
			return false, err
		}
		limits := runsdomain.ConcurrencyLimits{MaxConcurrent: settings.MaxConcurrent, MaxConcurrentByState: map[string]float64{}}
		for _, entry := range settings.MaxConcurrentByState {
			limits.MaxConcurrentByState[entry.Key] = entry.Value
		}
		// The states the limit may ask about, read only when the project limits work by ticket state.
		states := map[string]*string{}
		if len(settings.MaxConcurrentByState) > 0 {
			items := []*runRecord{run}
			for _, other := range live {
				if other.value.ProjectID == run.value.ProjectID {
					items = append(items, other)
				}
			}
			for _, item := range items {
				state, err := stateOf(ctx, item, fresh)
				if err != nil {
					return false, err
				}
				states[item.value.ID] = state
			}
		}
		return runsdomain.ConcurrencyCapped(run, live, func(item *runRecord) runsdomain.CountedWork {
			return runsdomain.CountedWork{ID: item.value.ID, ProjectID: item.value.ProjectID}
		}, limits, func(item *runRecord) *string { return states[item.value.ID] }), nil
	}
	started := slices.Clone(occupied)
	var queue []dispatchQueued
	// Work with a conductor of its own is advanced by that conductor, waiting for a retry or a session. A retry its
	// conductor claims is ordered among the rest of the waiting work, which it never overtakes.
	var onlyConductor *string
	if only != nil {
		if conductor, ok := only.value.Conductor.Get(); ok {
			onlyConductor = &conductor.ID
		}
	}
	for _, run := range all {
		if run.value.Status != cstore.RunStatusQueued {
			continue
		}
		conductor, conducted := run.value.Conductor.Get()
		if conducted && !(only != nil && onlyConductor != nil && conductor.ID == *onlyConductor) {
			continue
		}
		request, err := requestOf(ctx, run, false)
		if err != nil {
			return err
		}
		var ticket *cstore.TicketSnapshot
		if request != nil {
			if value, ok := request.Ticket.Get(); ok {
				ticket = &value
			}
		}
		queue = append(queue, dispatchQueued{work: runsdomain.QueuedWork{Run: run.value, Ticket: ticket}, run: run})
	}
	writes := func(ctx context.Context, run *runRecord) (bool, error) {
		if run.value.Kind != cstore.RunKindChange {
			return false, nil
		}
		key, err := writer(ctx, run)
		return writing[key], err
	}
	reserve := func(ctx context.Context, run *runRecord) error {
		if run.value.Kind != cstore.RunKindChange {
			return nil
		}
		key, err := writer(ctx, run)
		writing[key] = true
		return err
	}
	// startable reports whether waiting work could start now, judged without changing it.
	startable := func(ctx context.Context, run *runRecord) (bool, error) {
		held, err := r.held(ctx, run)
		if err != nil || held != "" {
			return false, err
		}
		if wait, err := waiting(ctx, run, false); err != nil || wait {
			return false, err
		}
		if busy, err := writes(ctx, run); err != nil || busy {
			return false, err
		}
		limited, err := capped(ctx, run, started, false)
		return !limited, err
	}
	slices.SortStableFunc(queue, func(a, b dispatchQueued) int { return runsdomain.ClaimOrder(a.work, b.work) })
	for _, item := range queue {
		queued := item.run
		if r.isStopping() || available <= 0 {
			break
		}
		if only != nil && queued.value.ID != only.value.ID {
			// Work ahead of the retry that could start goes first; the retry then waits for the ordinary claim.
			start, err := startable(ctx, queued)
			if err != nil {
				return err
			}
			if start {
				return nil
			}
			continue
		}
		held, err := r.held(ctx, queued)
		if err != nil {
			return err
		}
		if held == heldWait {
			continue
		}
		if held == heldCancel {
			var cancelled *runRecord
			err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
				cancelled = nil
				run, err := r.requireRun(ctx, queued.value.ID)
				if err != nil {
					return err
				}
				updated, err := r.putRun(ctx, run.object.Clone().Set("status", string(cstore.RunStatusCancelled)).
					Set("stage", "cancelled").Set("cancelRequested", true).Set("updatedAt", r.nowMS()), run.value.Revision)
				if err != nil {
					return err
				}
				if !domain.RunEnded(run.value.Status) {
					cancelled = updated
				}
				return nil
			})
			if err != nil {
				return err
			}
			if cancelled != nil {
				r.observeEnds([]*runRecord{cancelled})
			}
			continue
		}
		// A held request starts nothing.
		if wait, err := waiting(ctx, queued, false); err != nil {
			return err
		} else if wait {
			continue
		}
		if busy, err := writes(ctx, queued); err != nil {
			return err
		} else if busy {
			continue
		}
		if limited, err := capped(ctx, queued, started, false); err != nil {
			return err
		} else if limited {
			continue
		}
		if picks != nil {
			// Work the claim's own transaction would refuse takes no place either.
			if queued.value.Kind == cstore.RunKindAnalysis {
				pending, err := r.reevaluationPending(ctx, queued)
				if err != nil {
					return err
				}
				if pending {
					continue
				}
			}
			if slices.ContainsFunc(started, func(other *runRecord) bool {
				return other.value.ProjectID == queued.value.ProjectID && budget.RunBudget(other.value).ID == budget.RunBudget(queued.value).ID
			}) {
				continue
			}
			pick, err := picks(ctx, queued.value)
			if err != nil {
				return err
			}
			// Work whose connection's read failed keeps no place: the work after it takes it.
			if pick == Skip {
				continue
			}
			if pick == Wait {
				// Work whose ticket is being read keeps its place, unchanged; no work after it takes it meanwhile.
				started = append(started, queued)
				if err := reserve(ctx, queued); err != nil {
					return err
				}
				available--
				continue
			}
		}
		if refusal := r.checkAdmission(ctx, queued, false); refusal != nil {
			var refused *runRecord
			err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
				refused = nil
				current, err := r.requireRun(ctx, queued.value.ID)
				if err != nil {
					return err
				}
				code := codeOf(refusal)
				if code == "" {
					code = domain.InternalError
				}
				status := cstore.RunStatusFailed
				if code == domain.Cancelled {
					status = cstore.RunStatusCancelled
				}
				next := current.object.Clone().Set("status", string(status)).Set("stage", string(code)).Set("reason", string(code))
				if _, ok := current.value.Retry.Get(); ok {
					next.Set("retry", nil)
				}
				updated, err := r.putRun(ctx, next.Set("updatedAt", r.nowMS()), current.value.Revision)
				if err != nil {
					return err
				}
				if !domain.RunEnded(current.value.Status) {
					refused = updated
				}
				return nil
			})
			if err != nil {
				return err
			}
			if refused != nil {
				r.observeEnds([]*runRecord{refused})
			}
			continue
		}
		var claimed *runRecord
		err = r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			claimed = nil
			run, err := r.requireRun(ctx, queued.value.ID)
			if err != nil {
				return err
			}
			all, err := r.listRuns(ctx, nil)
			if err != nil {
				return err
			}
			var live []*runRecord
			for _, item := range all {
				if OccupiesSlot(item.value) {
					live = append(live, item)
				}
			}
			if run.value.Status != cstore.RunStatusQueued || len(live) >= r.ctx.Concurrency {
				return nil
			}
			if retry, ok := run.value.Retry.Get(); ok && retry.DueAt > r.nowMS() {
				return nil
			}
			if wait, err := waiting(ctx, run, true); err != nil || wait {
				return err
			}
			if limited, err := capped(ctx, run, live, true); err != nil || limited {
				return err
			}
			// Queued analysis keeps waiting, without failing, while its baseline's model re-evaluation is pending.
			if run.value.Kind == cstore.RunKindAnalysis {
				if pending, err := r.reevaluationPending(ctx, run); err != nil || pending {
					return err
				}
			}
			if slices.ContainsFunc(live, func(item *runRecord) bool {
				return item.value.ProjectID == run.value.ProjectID && budget.RunBudget(item.value).ID == budget.RunBudget(run.value).ID
			}) {
				return nil
			}
			if run.value.Kind == cstore.RunKindChange {
				for _, item := range live {
					if item.value.Kind != cstore.RunKindChange {
						continue
					}
					theirs, err := writer(ctx, item)
					if err != nil {
						return err
					}
					mine, err := writer(ctx, run)
					if err != nil {
						return err
					}
					if theirs == mine {
						return nil
					}
				}
			}
			// The operational settings and the turn limit in effect now are fixed for the run's executions: the
			// factory loop definition's Codex time limits for the factory loop's work.
			var settings factoryops.EffectiveOperations
			if factoryloopdomain.FactoryLoopRun(run.value) {
				settings, err = projectshandler.FactoryLoopOperations(ctx, r.ctx, run.value.ProjectID)
			} else {
				settings, err = operationsOf(ctx, run.value.ProjectID)
			}
			if err != nil {
				return err
			}
			now := r.nowMS()
			next := run.object.Clone().Set("status", string(cstore.RunStatusRunning)).Set("stage", "preparing").Set("activeSince", now)
			if execution := member(run.object, "execution"); nullish(execution) {
				maxTurns := float64(domain.FactoryTurns.Default)
				if agent := run.value.Profile.Factory; agent != nil && agent.Agent != nil && agent.Agent.MaxTurns != nil {
					maxTurns = *agent.Agent.MaxTurns
				}
				next.Set("execution", jsjson.Obj("stallMs", settings.StallMS, "readTimeoutMs", settings.ReadTimeoutMS, "maxTurns", maxTurns))
			} else {
				next.Set("execution", execution)
			}
			if conducted {
				conductor, err := NewConductor(now)
				if err != nil {
					return err
				}
				next.Set("conductor", conductor)
			}
			// A new claim starts its own executions; an earlier claim's is never followed again.
			claimed, err = r.putRun(ctx, next.Set("workId", nil).Set("updatedAt", now), run.value.Revision)
			return err
		})
		if err != nil {
			return err
		}
		if claimed == nil {
			continue
		}
		request, err := requestOf(ctx, claimed, false)
		if err != nil {
			return err
		}
		keys := platform.LogKeys{ProjectID: claimed.value.ProjectID, RunID: claimed.value.ID}
		if claimed.value.RequestID != nil {
			keys.RequestID = *claimed.value.RequestID
		}
		if request != nil {
			if ticket, ok := request.Ticket.Get(); ok && ticket.Identifier != nil {
				keys.Ticket = *ticket.Identifier
			}
		}
		if retry, ok := claimed.value.Retry.Get(); ok {
			failures := retry.Failures
			keys.Failures = &failures
		}
		r.ctx.Log("run.dispatched", keys)
		if err := claimedBy(ctx, claimed); err != nil {
			return err
		}
		started = append(started, claimed)
		if err := reserve(ctx, queued); err != nil {
			return err
		}
		available--
	}
	return nil
}

// held is why queued work cannot start now, as far as the work itself shows — the one judgement every claim and
// its candidates share: heldWait while this process runs it or its infrastructure retry is not due yet,
// heldCancel when its cancellation is recorded or its project is not active (a claim ends it then); "" otherwise.
// Its ticket, a limit and a writer of its repository are judged by the claim itself.
func (r *Runs) held(ctx context.Context, run *runRecord) (string, error) {
	if r.runningWork(run.value.ID) != nil {
		return heldWait, nil
	}
	if run.value.CancelRequested {
		return heldCancel, nil
	}
	raw, err := r.ctx.Store.Get(ctx, "projects", run.value.ProjectID)
	if err != nil {
		return "", err
	}
	if raw == nil {
		return heldCancel, nil
	}
	project, err := decode[cstore.Project]("projects", raw)
	if err != nil {
		return "", err
	}
	if project.Status != cstore.ProjectStatusActive {
		return heldCancel, nil
	}
	if retry, ok := run.value.Retry.Get(); ok && retry.DueAt > r.nowMS() {
		return heldWait, nil
	}
	return "", nil
}

// dispatchLive reads the running conductors at most once per pass: nil when they cannot be read now.
func dispatchLive(ctx context.Context, conductors ports.ConductorPort) func() map[string]struct{} {
	read, seen := false, map[string]struct{}(nil)
	return func() map[string]struct{} {
		if !read {
			read = true
			live, known, err := conductors.Live(ctx)
			if err == nil && known {
				seen = live
				if seen == nil {
					seen = map[string]struct{}{}
				}
			}
		}
		return seen
	}
}

// Dispatch is the dispatcher's pass. Queued work is claimed in the order and under the limits of Tick, each claim
// recording the run's new conductor, which conductors then starts; the run advances only by that conductor's
// steps. A conductor whose start was not confirmed is started again, which never starts a second one — but for
// running work that has to stop, which JudgeStops starts again only while the conductor's first step could still
// stop it by its deadline. A run whose confirmed conductor no longer runs gets a new conductor that continues from
// where the run stands, so a lost conductor neither ends nor repeats the run's work; queued work whose conductor is
// gone is claimed again like any queued work. Running work that has to stop is judged by JudgeStops, whose next
// due instant is the answer (nil for none). With options.Picks, the queued work that would take the free places
// now, in that order, is claimed as it answers: ticket work is claimed only on a read of its ticket made after it
// was picked, keeping its place meanwhile.
func (r *Runs) Dispatch(ctx context.Context, conductors ports.ConductorPort, options DispatchOptions) (*float64, error) {
	if failure := r.failed(); failure != nil {
		return nil, failure
	}
	if r.isStopping() {
		return nil, nil
	}
	if err := reviewhandler.SyncReviewTargets(ctx, r.ctx, nil); err != nil {
		return nil, err
	}
	// The running conductors are read only once a recorded one is old enough to have been lost.
	running := dispatchLive(ctx, conductors)
	runs, err := r.listRuns(ctx, nil)
	if err != nil {
		return nil, err
	}
	for _, run := range runs {
		conductor, ok := run.value.Conductor.Get()
		if !ok {
			continue
		}
		if !conductor.Confirmed {
			stop, err := r.mustStop(ctx, run)
			if err != nil {
				return nil, err
			}
			if !stop {
				if err := r.startConductor(ctx, conductors, run.value.ID, conductor.ID); err != nil {
					return nil, err
				}
			}
			continue
		}
		if r.nowMS()-conductor.Since < ports.ConductorTakeoverMS {
			continue
		}
		// Work that has to stop is judged below, without the takeover delay.
		if stop, err := r.mustStop(ctx, run); err != nil {
			return nil, err
		} else if stop {
			continue
		}
		if conductor.Ended == nil || !*conductor.Ended {
			seen := running()
			if seen == nil {
				continue
			}
			if _, listed := seen[conductor.ID]; listed {
				continue
			}
		}
		// Plain queued work, cancelled and resumed or never claimed again, waits for an ordinary claim. A completed
		// change whose publication is still to be made is published by its new conductor.
		resumes := run.value.Status == cstore.RunStatusRunning || run.value.Stage == "worker_waiting" || run.value.Stage == "retry_waiting"
		if _, err := r.reassign(ctx, conductors, run.value.ID, conductor.ID, func(current *runRecord) bool {
			return unpublished(current.value) ||
				(resumes && (current.value.Status == cstore.RunStatusRunning || current.value.Status == cstore.RunStatusQueued))
		}); err != nil {
			return nil, err
		}
	}
	next, err := r.JudgeStops(ctx, conductors, nil)
	if err != nil {
		return nil, err
	}
	err = r.claimQueued(ctx, func(ctx context.Context, run *runRecord) error {
		conductor, _ := run.value.Conductor.Get()
		return r.startConductor(ctx, conductors, run.value.ID, conductor.ID)
	}, true, nil, options.Picks)
	if err != nil {
		return nil, err
	}
	return next, nil
}

// startConductor starts a recorded conductor and confirms it; an unconfirmed start is repeated by the next pass.
func (r *Runs) startConductor(ctx context.Context, conductors ports.ConductorPort, runID, conductor string) error {
	if err := conductors.Start(ctx, runID, conductor); err != nil {
		return nil
	}
	return r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := r.requireRun(ctx, runID)
		if err != nil {
			return err
		}
		recorded, ok := current.value.Conductor.Get()
		if !ok || recorded.ID != conductor || recorded.Confirmed {
			return nil
		}
		object, _ := current.object.Object("conductor")
		_, err = r.putRun(ctx, current.object.Clone().Set("conductor", object.Clone().Set("confirmed", true)).Set("updatedAt", r.nowMS()),
			current.value.Revision)
		return err
	})
}

// ConductorsEnded records that the executions of the conductors ended, as the end of each reported when it started
// a dispatcher pass: a run that still names one of them is no longer followed by it, whatever the running
// executions list — which may lag behind an execution's end — in this pass and every later one. Its stop is then
// judged like that of any run whose conductor ended, and its conductor is replaced as for a lost one. An
// execution's name is never started again, so the record never needs undoing.
func (r *Runs) ConductorsEnded(ctx context.Context, ended []string) error {
	if len(ended) == 0 {
		return nil
	}
	runs, err := r.listRuns(ctx, nil)
	if err != nil {
		return err
	}
	for _, run := range runs {
		conductor, ok := run.value.Conductor.Get()
		if !ok || conductor.ID == "" || !slices.Contains(ended, conductor.ID) || (conductor.Ended != nil && *conductor.Ended) {
			continue
		}
		id := conductor.ID
		err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := r.getRun(ctx, run.value.ID)
			if err != nil || current == nil {
				return err
			}
			recorded, ok := current.value.Conductor.Get()
			if !ok || recorded.ID != id || (recorded.Ended != nil && *recorded.Ended) {
				return nil
			}
			object, _ := current.object.Object("conductor")
			_, err = r.putRun(ctx, current.object.Clone().Set("conductor", object.Clone().Set("ended", true)), current.value.Revision)
			return err
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// UnconfirmedEnd records running work as having an unconfirmed end (unknown in stage termination_unknown), with
// its active time up to now; see JudgeStops. Its conductor stays recorded, so a step that still comes ends the
// work it follows. Nothing happens to work that is no longer running, or when the record cannot be written. The
// execution segment this ends — from the claim, or from the earliest active start or conductor of the work — gets
// its one span here, with the outcome unknown, as a step that marks its own work does; confirming the end later
// counts the end and adds no second span (see ConfirmEnds). The same write records that the segment's span went
// under the conductor the work names (segmentSpanned), so a step of that conductor still inside its execution,
// which ends the same segment later, sends none.
func (r *Runs) UnconfirmedEnd(ctx context.Context, id string) {
	segmentStart := r.nowMS()
	var marked *runRecord
	err := r.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
		marked = nil
		current, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if current.value.Status != cstore.RunStatusRunning {
			return nil
		}
		now := r.nowMS()
		segmentStart = now
		if current.value.ActiveSince != nil {
			segmentStart = math.Min(segmentStart, *current.value.ActiveSince)
		}
		conductor, conducted := current.value.Conductor.Get()
		if conducted {
			segmentStart = math.Min(segmentStart, conductor.Since)
		}
		next := budget.EndedActiveTime(current.object.Clone(), current.value, r.nowMS()).Set("status", string(cstore.RunStatusUnknown)).
			Set("stage", "termination_unknown").Set("reason", string(domain.OutcomeUnknown))
		if _, ok := current.value.Retry.Get(); ok {
			next.Set("retry", nil)
		}
		var spanned any
		if conducted {
			spanned = conductor.ID
		}
		marked, err = r.putRun(ctx, next.Set("segmentSpanned", spanned).Set("updatedAt", r.nowMS()), current.value.Revision)
		return err
	})
	if err != nil || marked == nil {
		return
	}
	r.logEnd(ctx, marked)
	r.observeEnd(marked, &segmentStart, float64(len(marked.value.Attempts)), true, true)
}
