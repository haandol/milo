package controlhandler

import (
	"context"
	"math"
	"slices"
	"sync"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

// RemotePollMS is how often, at most, a pass without due projects reads the pull requests of every project.
const RemotePollMS = 10_000

// Due is the projects whose tick a pass is: their pull requests are read at it. A nil Due is no tick, which
// reads every project's pull requests at most every RemotePollMS; an empty one reads none.
type Due map[string]bool

// PassOptions are the parts a caller does itself and leaves out of a pass: the re-read of tickets, the polls of
// the connections, the reconciliation of pull requests, and the work the pass starts beside itself —
// factory-definition reads, ticket write-back and the gauges.
type PassOptions struct {
	SkipTickets bool
	SkipPolls   bool
	SkipRemote  bool
	SkipBeside  bool
}

// RemoteOptions are what a reconciliation of pull requests and remote receipts does besides the duties it
// always has.
type RemoteOptions struct {
	// Cleanup does only the duties: the unclear receipts of every project, and the merge queues of projects that
	// are not active.
	Cleanup bool
	// Heads also reads, whatever its project's tick, each open pull request of an active CodeCommit project in
	// apply mode, and processes the tier of one whose head moved, is neither judged nor held, or is judged
	// without the rule its judgment sets, so every scheduled pass leaves each such head held to two approvals
	// until it is judged, and a judged head with its judgment's rule.
	Heads bool
}

// Loop coordinates durable intake, admitted work and the reconciliation of remote outcomes for one controller.
// Its pass, reconciliation and beside work each run once at a time: a call while one runs does nothing. A
// failure of one duty changes nothing a later pass cannot try again and never stops the others; a failure to
// read the work itself ends the pass with it.
type Loop struct {
	c *platform.Context
	s LoopServices

	mu         sync.Mutex
	idle       *sync.Cond
	ticking    bool
	remoting   bool
	lastRemote int64
	observing  bool
	writing    bool
	background int
}

// NewLoop is the control loop of the context over the services.
func NewLoop(c *platform.Context, services LoopServices) *Loop {
	l := &Loop{c: c, s: services}
	l.idle = sync.NewCond(&l.mu)
	return l
}

// beside runs the part of the work beside the loop, tracked until it ends (see Settled); a panic changes nothing
// else and is logged under the part's name (see platform.Context.LogUnrecorded).
func (l *Loop) beside(part string, work func()) {
	l.mu.Lock()
	l.background++
	l.mu.Unlock()
	go func() {
		defer func() {
			if recover() != nil {
				l.c.LogUnrecorded(part, platform.ErrPanicked, platform.LogKeys{})
			}
			l.mu.Lock()
			l.background--
			if l.background == 0 {
				l.idle.Broadcast()
			}
			l.mu.Unlock()
		}()
		work()
	}()
}

// Settled waits for the work a pass or Beside started beside the loop — factory-definition reads, ticket
// write-back and the gauges' store reads — which a pass that ends with its process (a Lambda invocation) waits
// for. Sending telemetry is not part of it.
func (l *Loop) Settled() {
	l.mu.Lock()
	defer l.mu.Unlock()
	for l.background > 0 {
		l.idle.Wait()
	}
}

// Quiet reports, without waiting, whether the work beside the loop has settled (see Settled).
func (l *Loop) Quiet() bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.background == 0
}

// Beside starts the work the loop runs beside itself, each unless it runs already: repository factory
// definitions are read — a large snapshot never delays work — and ticket write-back runs — a slow tracker never
// delays or changes work. Neither starts a project's read or a ticket's write after until (milliseconds since
// the epoch; +Inf for no bound): what it leaves is read or written by a later pass. It answers at once; the work
// goes on without ctx's cancellation, and Settled waits for it.
func (l *Loop) Beside(ctx context.Context, until float64) {
	ctx = context.WithoutCancel(ctx)
	l.mu.Lock()
	observe, write := !l.observing, !l.writing
	l.observing, l.writing = true, true
	l.mu.Unlock()
	if observe {
		l.beside("factory_definitions", func() {
			defer l.done(&l.observing)
			// Each project's observation keeps its own record; the next pass reads again.
			l.c.LogUnrecorded("factory_definitions", l.s.FactoryDefinitions.ObserveAll(ctx, until), platform.LogKeys{})
		})
	}
	if write {
		l.beside("ticket_write_back", func() {
			defer l.done(&l.writing)
			// Each ticket records its own failure.
			l.c.LogUnrecorded("ticket_write_back", l.s.Tickets.ReconcileAll(ctx, until), platform.LogKeys{})
		})
	}
}

func (l *Loop) done(flag *bool) {
	l.mu.Lock()
	*flag = false
	l.mu.Unlock()
}

// claim sets flag unless it is set, reporting whether it did.
func (l *Loop) claim(flag *bool) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if *flag {
		return false
	}
	*flag = true
	return true
}

// asAdmin runs work under the authority of the project's current administrator, if it has one; a failure of
// work changes nothing the next pass cannot try again.
func (l *Loop) asAdmin(ctx context.Context, projectID string, work func(admin *cstore.User) error) error {
	admin, err := l.c.Administrator(ctx, projectID)
	if err != nil {
		return err
	}
	if admin != nil {
		// What work left is reconciled by a later pass.
		_ = work(admin)
	}
	return nil
}

// Pass is the periodic pass; one while another runs does nothing. Running work is reconciled first, then the
// connections due are polled, pattern reviews whose slot came start, ended requests give their cached workspace
// back, relocated models renew, split requests settle and every request whose work is due is admitted, signals
// start their reviews, and last the pull requests and remote receipts are reconciled (see Remote) and the work
// beside the loop starts (see Beside), each part a caller does itself left out (see PassOptions). Intake polls and
// ticket re-reads each keep their own interval; given due, a pass reads the pull requests of those projects only
// (see Due). A dispatcher tick leaves the polls and re-reads out, which it runs beside itself. A failure to read
// the work ends the pass with it; nothing it started stays running but the work beside the loop.
func (l *Loop) Pass(ctx context.Context, due Due, options PassOptions) error {
	if !l.claim(&l.ticking) {
		return nil
	}
	defer l.done(&l.ticking)
	c := l.c
	// Running work is reconciled first: the tickets of waiting and running work are read again by id, once per
	// connection, at its project's interval.
	if !options.SkipTickets {
		// Work keeps running; the next interval reads again.
		c.LogUnrecorded("ticket_reconciliation", l.s.TicketReconciliation.ReconcileAll(ctx), platform.LogKeys{})
	}
	// Each project's connections are polled at its own poll interval, the installation default otherwise.
	var polling []*cstore.EventConnection
	if !options.SkipPolls {
		connections, err := listRecords[cstore.EventConnection](ctx, c, "eventConnections", nil)
		if err != nil {
			return err
		}
		for _, item := range connections {
			connection := item.Value
			if !connection.Enabled || !ticketsdomain.PolledTracker(c.Events, string(connection.Provider)) {
				continue
			}
			if connection.LastPolledAt != nil && *connection.LastPolledAt != 0 {
				operations, err := projectshandler.ProjectOperations(ctx, c, connection.ProjectID)
				if err != nil {
					return err
				}
				if float64(c.Now())-*connection.LastPolledAt < operations.PollIntervalMS {
					continue
				}
			}
			polling = append(polling, connection)
		}
	}
	l.pollTogether(ctx, polling)
	// A project's pattern review runs at its administrator's schedule, at the first pass after each slot; each
	// slot is recorded only once handled, and the next pass tries again.
	c.LogUnrecorded("pattern_reviews", l.s.PatternPeriods.Due(ctx), platform.LogKeys{})
	// Requests that ended give their cached workspace back; each removal is recorded once tried.
	c.LogUnrecorded("workspace_discard", runshandler.DiscardEndedWorkspaces(ctx, c), platform.LogKeys{})
	projects, err := listRecords[cstore.Project](ctx, c, "projects", nil)
	if err != nil {
		return err
	}
	for _, project := range projects {
		// A moved source or a concurrent adoption leaves the result waiting for its owners.
		c.LogUnrecorded("reevaluation_renewal", l.renewFinishedReevaluation(ctx, project.Value.ID),
			platform.LogKeys{ProjectID: project.Value.ID})
	}
	// Split requests end when their children did, and a cancelled parent stops its children before any of them
	// is scheduled in this pass; the next pass settles again.
	c.LogUnrecorded("split_settlement", requestshandler.SettleSplits(ctx, c), platform.LogKeys{})
	if err := l.admitRequests(ctx); err != nil {
		return err
	}
	if err := l.startReviews(ctx); err != nil {
		return err
	}
	if !options.SkipRemote {
		if err := l.Remote(ctx, due, RemoteOptions{}); err != nil {
			return err
		}
	}
	if !options.SkipBeside {
		l.Beside(ctx, math.Inf(1))
		// Gauges are read beside the loop and only queued here; the invocation that runs the pass sends them when
		// it ends, so a slow or failing provider never holds the pass. Telemetry never changes the work it
		// describes.
		detached := context.WithoutCancel(ctx)
		l.beside("telemetry_snapshot", func() {
			l.c.LogUnrecorded("telemetry_snapshot", l.s.Telemetry.Snapshot(detached), platform.LogKeys{})
		})
	}
	return nil
}

// pollTogether polls connections side by side, each within the time of one poll, every provider request of it
// included, so no tracker delays another connection's poll. A poll the time ends keeps its cursor and goes on at
// its next pass; a failure category is already stored with the connection.
func (l *Loop) pollTogether(ctx context.Context, connections []*cstore.EventConnection) {
	var group sync.WaitGroup
	for _, connection := range connections {
		group.Go(func() {
			// A poll's failure category is stored with its connection; a panic is only logged.
			defer func() {
				if recover() != nil {
					l.c.LogUnrecorded("intake_poll", platform.ErrPanicked,
						platform.LogKeys{ProjectID: connection.ProjectID, ConnectionID: connection.ID})
				}
			}()
			_, _ = l.s.Intake.PollScheduled(ctx, connection.ID, 0, nil)
		})
	}
	group.Wait()
}

// renewRelocation renews, on the current baseline and under the administrator's authority with its own audit
// entry, the project's latest adoption when a finished re-evaluation only relocated its citations. Any other
// result waits for its owners' adoption.
func (l *Loop) renewRelocation(ctx context.Context, admin *cstore.User, projectID string, reevaluation *requestshandler.Reevaluation) error {
	candidate, err := requestshandler.RenewableRelocation(ctx, l.c.Store, reevaluation)
	if err != nil || candidate == nil {
		return err
	}
	_, err = l.s.Baselines.AdoptOntology(ctx, admin, projectID, candidate.Value.ID, int64(candidate.Value.Revision),
		profilehandler.OntologyRelocation)
	return err
}

// renewFinishedReevaluation renews a relocated model even when no request waits in the queue any more, for
// example after the re-evaluation was queued for a request returned to confirmation and analysed again.
func (l *Loop) renewFinishedReevaluation(ctx context.Context, projectID string) error {
	c := l.c
	project, err := requireRecord[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return err
	}
	if project.Value.Status != cstore.ProjectStatusActive || text(project.Value.BaselineID) == "" {
		return nil
	}
	baseline, err := getRecord[cstore.Baseline](ctx, c, "baselines", *project.Value.BaselineID)
	if err != nil {
		return err
	}
	if baseline == nil || baseline.Value.Status != cstore.BaselineStatusAdopted || text(baseline.Value.AdoptedSHA) == "" {
		return nil
	}
	reevaluation, err := requestshandler.ModelReevaluation(ctx, c.Store, project.Value, baseline.Value, *baseline.Value.AdoptedSHA)
	if err != nil || reevaluation == nil {
		return err
	}
	if candidate, err := requestshandler.RenewableRelocation(ctx, c.Store, reevaluation); err != nil || candidate == nil {
		return err
	}
	admin, err := c.Administrator(ctx, projectID)
	if err != nil || admin == nil {
		return err
	}
	return l.renewRelocation(ctx, admin, projectID, reevaluation)
}

// refreshUnderstanding prepares current project understanding under the current administrator's authority
// before waiting requests are analysed. A stale baseline gets one candidate for the current branch version. That
// candidate renews the baseline automatically only when it proposes no harness change, conflict or unknown area
// and no harness, decision or factory definition file changed since the previously administrator-adopted
// version except through provider-confirmed merged Milo change PRs; any other candidate waits for an
// administrator's adoption. A current baseline without its model gets a re-evaluation whose byte-preserving
// relocation renews the latest model adopted by an administrator or designated domain expert. It reports true
// while that preparation is pending so analysis does not start from stale understanding. Without an enabled
// administrator, and once the preparation finished without renewing, nothing is held: analysis then shows the
// missing or outdated model as needing confirmation.
func (l *Loop) refreshUnderstanding(ctx context.Context, projectID string) (bool, error) {
	c := l.c
	project, err := requireRecord[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return false, err
	}
	if text(project.Value.BaselineID) == "" {
		return false, nil
	}
	admin, err := c.Administrator(ctx, projectID)
	if err != nil || admin == nil {
		return false, err
	}
	source, err := c.CurrentSource(ctx, admin.ID, projectID)
	if err != nil {
		return false, err
	}
	baseline, err := requireRecord[cstore.Baseline](ctx, c, "baselines", *project.Value.BaselineID)
	if err != nil {
		return false, err
	}
	if baseline.Value.Status != cstore.BaselineStatusAdopted || text(baseline.Value.AdoptedSHA) != source.BranchSHA ||
		baseline.Value.AdoptedSHA == nil {
		runs, err := listRecords[cstore.RunsClass](ctx, c, "runs", &projectID)
		if err != nil {
			return false, err
		}
		var refreshes []*cstore.RunsClass
		for _, run := range values(runs) {
			if run.SourceSHA == source.BranchSHA && ticketshandler.PreparesBaseline(run, baseline.Value) {
				refreshes = append(refreshes, run)
			}
		}
		slices.SortStableFunc(refreshes, func(a, b *cstore.RunsClass) int { return compare(b.CreatedAt, a.CreatedAt) })
		if len(refreshes) == 0 {
			if _, err := l.s.Runs.Enqueue(ctx, admin, projectID, cstore.TaskKindBaseline, nil, runshandler.EnqueueOptions{}); err != nil {
				return false, err
			}
			return true, nil
		}
		refresh := refreshes[0]
		if !requestshandler.FinishedRun(refresh) {
			return true, nil
		}
		// Only a tree that changes no reviewed document beyond merged Milo change PRs renews automatically.
		if text(refresh.ResultID) == "" {
			return false, nil
		}
		raw, err := l.s.Baselines.RenewAfterMerge(ctx, admin, projectID, *refresh.ResultID)
		if err != nil {
			return false, err
		}
		if raw == nil || string(raw) == "null" {
			return false, nil
		}
		if baseline, err = parseRecord[cstore.Baseline]("baselines", raw); err != nil {
			return false, err
		}
	}
	reevaluation, err := requestshandler.ModelReevaluation(ctx, c.Store, project.Value, baseline.Value, source.BranchSHA)
	if err != nil || reevaluation == nil {
		return false, err
	}
	if reevaluation.Run == nil {
		if _, err := l.s.Runs.Enqueue(ctx, admin, projectID, cstore.TaskKindOntology, nil, runshandler.EnqueueOptions{}); err != nil {
			return false, err
		}
		return true, nil
	}
	if !requestshandler.FinishedRun(reevaluation.Run.Value) {
		return true, nil
	}
	if err := l.renewRelocation(ctx, admin, projectID, reevaluation); err != nil {
		return false, err
	}
	return false, nil
}

func compare(a, b float64) int {
	switch {
	case a < b:
		return -1
	case a > b:
		return 1
	}
	return 0
}

// Outcomes of a request's premise check in a pass.
const (
	premisesMoved = "moved"
	premisesKept  = "kept"
)

// branches observe each project's branch once per owner and pass; a failed observation is nil and confirms no
// premise.
type branches struct {
	c        *platform.Context
	observed map[string]*string
}

func (b *branches) of(ctx context.Context, projectID, userID string) *string {
	key := projectID + ":" + userID
	if sha, ok := b.observed[key]; ok {
		return sha
	}
	var sha *string
	if user, err := b.c.User(ctx, userID); err == nil {
		if source, err := b.c.CurrentSource(ctx, user.ID, projectID); err == nil {
			sha = &source.BranchSHA
		}
	}
	b.observed[key] = sha
	return sha
}

// admitRequests admits each request's due work: analysis of a received request, decision drafting of one that
// needs decisions without any, the redraft of a returned decision, once per return, and code work of a ready one,
// checking first, for work that stopped or decisions
// that wait for review, the premises it rests on.
func (l *Loop) admitRequests(ctx context.Context) error {
	c := l.c
	refreshing := map[string]bool{}
	observed := &branches{c: c, observed: map[string]*string{}}
	requests, err := listRecords[cstore.WorkRequest](ctx, c, "requests", nil)
	if err != nil {
		return err
	}
	for _, item := range requests {
		request := item.Value
		stored, err := requireRecord[cstore.Project](ctx, c, "projects", request.ProjectID)
		if err != nil {
			return err
		}
		project := stored.Value
		if project.Status != cstore.ProjectStatusActive || text(project.BaselineID) == "" {
			continue
		}
		// A request held by its ticket's state, or whose ticket an event already showed outside the selection,
		// starts nothing until the ticket is back.
		waits, err := l.s.TicketWaits.WaitsForTicket(ctx, request)
		if err != nil {
			return err
		}
		if waits {
			continue
		}
		// A ticket request whose failed review asks its requester nothing, only what Milo itself had to make
		// ready or confirm, is no verdict of the requester's: the latest revision's review is withdrawn and its
		// content waits for its review again, which starts once its premise is ready, without an edit.
		if request.State == cstore.NeedsClarification && l.s.TicketReviews.NeedsTicketReview(request) {
			caused, err := l.s.TicketReviews.MiloCausedReview(ctx, request)
			if err != nil {
				return err
			}
			if caused {
				successor, err := requestshandler.SuccessorRevision(ctx, c.Store, request)
				if err != nil {
					return err
				}
				if successor == nil {
					// A refused or conflicting write is tried again at a later pass; the request starts nothing now.
					_ = c.Store.Atomic(ctx, func(ctx context.Context) error {
						if err := c.CheckControl(ctx); err != nil {
							return err
						}
						_, err := l.s.TicketReviews.ReopenMiloCausedReview(ctx, request)
						return err
					})
				}
				continue
			}
		}
		var kind cstore.TaskKind
		switch {
		case request.State == cstore.Received:
			kind = cstore.TaskKindAnalysis
		case request.State == cstore.NeedsDecision && len(request.DecisionIDS) == 0:
			kind = cstore.TaskKindDecision
		case request.State == cstore.Ready:
			kind = cstore.TaskKindChange
		}
		var evolution *record[cstore.Evolution]
		if text(project.EvolutionID) != "" {
			if evolution, err = getRecord[cstore.Evolution](ctx, c, "evolutions", *project.EvolutionID); err != nil {
				return err
			}
		}
		evolving := false
		if evolution != nil && text(evolution.Value.RequestID) != "" {
			evolved, err := requireRecord[cstore.WorkRequest](ctx, c, "requests", *evolution.Value.RequestID)
			if err != nil {
				return err
			}
			evolving = evolved.Value.LogicalKey == request.LogicalKey
		}
		owner := request.InitiatorID
		if request.AssigneeID != nil {
			owner = *request.AssigneeID
		}
		projectRuns, err := listRecords[cstore.RunsClass](ctx, c, "runs", &project.ID)
		if err != nil {
			return err
		}
		var requestRuns []*cstore.RunsClass
		for _, run := range values(projectRuns) {
			if run.RequestID != nil && *run.RequestID == request.ID {
				requestRuns = append(requestRuns, run)
			}
		}
		var baseline *cstore.Baseline
		if kind == cstore.TaskKindAnalysis {
			found, err := getRecord[cstore.Baseline](ctx, c, "baselines", *project.BaselineID)
			if err != nil {
				return err
			}
			if found != nil {
				baseline = found.Value
			}
		}
		// A ticket request's analysis is its ticket's review: one that ended without a verdict and is tried again
		// within the request's limits starts the next attempt.
		reviewed := l.s.TicketReviews.NeedsTicketReview(request)
		var sessions []*cstore.RunsClass
		for _, run := range requestRuns {
			if kind != "" && string(run.Kind) == string(kind) &&
				(!evolving || (run.EvolutionID != nil && *run.EvolutionID == evolution.Value.ID)) &&
				!requestshandler.OutdatedAnalysis(run, project.BaselineID, baseline) &&
				!(reviewed && requestshandler.RetriedReview(run)) {
				sessions = append(sessions, run)
			}
		}
		// Decisions that wait for review while none of the request's work runs.
		reviewing := request.State == cstore.NeedsDecision && len(request.DecisionIDS) > 0 &&
			!slices.ContainsFunc(requestRuns, func(run *cstore.RunsClass) bool { return !domain.RunEnded(run.Status) })
		// A ready request whose code work stopped without delivering, with or without changes, and a request
		// whose decisions wait for review, is checked against its analysis premises and the adopted meaning first,
		// so a replaced revision, moved source, renewed baseline, switched ontology, changed adopted meaning or
		// stale decision basis becomes visible confirmation instead of a silently refused retry, resume,
		// publication or approval. Work that is executing or delivered its result keeps the request. A ticket
		// request whose content passed its review, including one waiting for its decisions to be drafted, is not
		// reviewed again: a changed premise other than a newer revision analyses it again with its review fixed,
		// and then drafts the decisions that analysis changed again (see requestshandler.PassedTicketWork).
		drafting := kind == cstore.TaskKindDecision && reviewed && len(sessions) == 0
		stopped := kind == cstore.TaskKindChange && !slices.ContainsFunc(sessions, func(run *cstore.RunsClass) bool {
			return run.ResultID != nil || !(run.Status == cstore.RunStatusFailed || run.Status == cstore.RunStatusCancelled ||
				run.Status == cstore.AwaitingUser ||
				(run.Status == cstore.AwaitingExternal && run.Stage == "publication_waiting" && text(run.Reason) == "conflict"))
		})
		task := kind
		if drafting || stopped || reviewing {
			branchSHA := observed.of(ctx, project.ID, owner)
			if branchSHA == nil {
				continue
			}
			outcome, err := l.checkPremises(ctx, item, project.ID, owner, *branchSHA)
			if err != nil || outcome == premisesMoved {
				continue
			}
			if outcome == requestshandler.PassedTicketAnalysis || outcome == requestshandler.PassedTicketDecision {
				// Once per analysis the request holds: an analysis since then that runs, or ended without being
				// tried again, as on a template error, starts no other, and neither does a decision drafting since.
				analysed := math.Inf(-1)
				for _, run := range requestRuns {
					if run.Kind == cstore.RunKindAnalysis && run.Status == cstore.RunStatusCompleted {
						analysed = math.Max(analysed, run.CreatedAt)
					}
				}
				since := slices.ContainsFunc(requestRuns, func(run *cstore.RunsClass) bool {
					return string(run.Kind) == outcome && run.CreatedAt > analysed &&
						(outcome == requestshandler.PassedTicketDecision || !requestshandler.RetriedReview(run))
				})
				if since {
					continue
				}
				task = cstore.TaskKind(outcome)
			} else if reviewing {
				returned, err := requestshandler.PendingRedraft(ctx, c.Store, request, requestRuns)
				if err != nil {
					return err
				}
				if returned != nil {
					task = cstore.TaskKindDecision
				}
			}
		}
		// A replaced input revision starts no further work; its newer revision is analysed instead. A subtask of a
		// replaced parent revision waits until the newer parent revision's analysis settles it.
		if task == "" || (task == kind && len(sessions) > 0) {
			continue
		}
		successor, err := requestshandler.SuccessorRevision(ctx, c.Store, request)
		if err != nil {
			return err
		}
		if successor != nil {
			continue
		}
		replaced, err := requestshandler.ParentRevisionReplaced(ctx, c.Store, request)
		if err != nil {
			return err
		}
		if replaced {
			continue
		}
		// A subtask's code work waits until every subtask it depends on merged or ended without a change.
		if task == cstore.TaskKindChange && len(request.DependsOn) > 0 {
			waiting, err := l.unfinishedDependencies(ctx, request, project.ID)
			if err != nil {
				return err
			}
			if waiting {
				continue
			}
		}
		// A ticket's review that ended in a failure tried again starts its next attempt once its wait passed.
		if task == cstore.TaskKindAnalysis && reviewed {
			if due := requestshandler.ReviewRetryDue(requestRuns); due != nil && float64(c.Now()) < *due {
				continue
			}
		}
		if task == cstore.TaskKindAnalysis {
			holding, ok := refreshing[project.ID]
			if !ok {
				// A preparation that cannot run holds nothing: the analysis reports the missing or outdated model as
				// needing confirmation.
				holding, err = l.refreshUnderstanding(ctx, project.ID)
				holding = holding && err == nil
				refreshing[project.ID] = holding
			}
			if holding {
				continue
			}
		}
		if task == cstore.TaskKindDecision {
			// Work resting on meaning the adopted model now states differently is moved to visible confirmation
			// instead of being retried against a gate it can no longer pass.
			var moved []string
			err := c.Store.Atomic(ctx, func(ctx context.Context) error {
				if err := c.CheckControl(ctx); err != nil {
					return err
				}
				var err error
				moved, err = requestshandler.RequireMeaningReconfirmation(ctx, c, l.s.TicketReviews, l.s.Approvals, project.ID, owner,
					[]string{request.ID})
				return err
			})
			if err != nil || len(moved) > 0 {
				continue
			}
		}
		user, err := c.User(ctx, owner)
		if err != nil {
			continue
		}
		// Missing current authority or prerequisites leaves the request visible for review.
		requestID := request.ID
		_, err = l.s.Runs.Enqueue(ctx, user, project.ID, task, &requestID, runshandler.EnqueueOptions{})
		if err != nil && domain.Safe(err).Code == domain.BudgetExhausted && task == cstore.TaskKindDecision {
			// A refused or conflicting write is tried again at a later pass, as the redraft then is.
			_ = c.Store.Atomic(ctx, func(ctx context.Context) error {
				if err := c.CheckControl(ctx); err != nil {
					return err
				}
				return requestshandler.RecordRefusedRedraft(ctx, c, request.ID)
			})
		}
	}
	return nil
}

// checkPremises checks, in one transaction under the lease, the request's premises against the adopted meaning
// and the observed branch: the request moved to confirmation (premisesMoved), kept as it is (premisesKept), or
// the work a ticket request whose content passed its review does next (see requestshandler.PassedTicketWork).
// A passed ticket's premises are found once: confirmation takes them while the request is still the revision
// they were found for.
func (l *Loop) checkPremises(ctx context.Context, request *record[cstore.WorkRequest], projectID, owner, branchSHA string) (string, error) {
	c := l.c
	var outcome string
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		if err := c.CheckControl(ctx); err != nil {
			return err
		}
		moved, err := requestshandler.RequireMeaningReconfirmation(ctx, c, l.s.TicketReviews, l.s.Approvals, projectID, owner,
			[]string{request.Value.ID})
		if err != nil {
			return err
		}
		if len(moved) > 0 {
			outcome = premisesMoved
			return nil
		}
		reasons, passed, err := requestshandler.PassedTicketPremises(ctx, c, l.s.TicketReviews,
			requestshandler.Request{Value: request.Value, Object: request.Object}, branchSHA)
		if err != nil {
			return err
		}
		var premises []string
		if passed {
			if work := requestshandler.PassedTicketWork(reasons); work != "" {
				outcome = work
				return nil
			}
			premises = append([]string{}, reasons...)
		}
		confirmed, err := requestshandler.RequirePremiseConfirmation(ctx, c, l.s.TicketReviews, request.Value, owner, branchSHA, premises)
		if err != nil {
			return err
		}
		outcome = premisesKept
		if confirmed {
			outcome = premisesMoved
		}
		return nil
	})
	return outcome, err
}

// unfinishedDependencies reports whether a subtask still waits for a subtask it depends on.
func (l *Loop) unfinishedDependencies(ctx context.Context, request *cstore.WorkRequest, projectID string) (bool, error) {
	c := l.c
	requests, err := listRecords[cstore.WorkRequest](ctx, c, "requests", &projectID)
	if err != nil {
		return false, err
	}
	runs, err := listRecords[cstore.RunsClass](ctx, c, "runs", &projectID)
	if err != nil {
		return false, err
	}
	pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", &projectID)
	if err != nil {
		return false, err
	}
	return len(requestshandler.UnfinishedDependencies(request, values(requests), values(runs), values(pulls))) > 0, nil
}

// startReviews starts the review of each request iteration a person's feedback or a pull request outcome
// signalled; review completion never does.
func (l *Loop) startReviews(ctx context.Context) error {
	c := l.c
	reviews, err := listRecords[cstore.Review](ctx, c, "reviews", nil)
	if err != nil {
		return err
	}
	for _, item := range reviews {
		review := item.Value
		if review.Status != cstore.ReviewStatusPending || review.Kind != cstore.ReviewKindWorkflow || text(review.RequestID) == "" {
			continue
		}
		if text(review.Evidence.SignalDigest) == "" {
			continue
		}
		request, err := requireRecord[cstore.WorkRequest](ctx, c, "requests", *review.RequestID)
		if err != nil {
			return err
		}
		owner := request.Value.InitiatorID
		if request.Value.AssigneeID != nil {
			owner = *request.Value.AssigneeID
		}
		user, err := c.User(ctx, owner)
		if err != nil {
			continue
		}
		// Missing authority, a stop condition or an exhausted budget leaves the review pending and visible.
		_, _ = l.s.Evolutions.RequestReview(ctx, user, review.ProjectID, review.ID, review.Revision)
	}
	return nil
}

// sent reports whether an operation's write was sent and its outcome is still open.
func sent(operation *cstore.Operation) bool {
	return operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown
}

// Remote is the reconciliation of pull requests and remote receipts with the source providers. Its duties come
// first and cover every project, active or not, whatever due: publications, commits, merge cancellations and tier
// writes whose answer was unclear are read back — never sent again — and a provider merge queue Milo started for a
// project that is not active is withdrawn again, and what the provider did with it read back, until the provider
// shows it gone. With Cleanup that is all. Otherwise benchmarks advance, and each open pull request of an active
// project is read again, classified, merged and landed as its processing mode allows: given due, only those
// projects', at their tick; without it, all of them at most every RemotePollMS. Each pull request of a request's
// change Milo recorded closed on a provider that reopens one is read again with them (see rereadClosed), and
// nothing more while it stays closed: one a person reopened is reconciled as any open one from then on, unless a
// later pull request of its logical change superseded it, which stays closed in Milo's record, and a merge of
// either is recorded with who made it. With Heads, the open pull requests of CodeCommit projects in apply mode
// that due leaves out are read for a new head as well. A reconciliation while one runs does nothing.
func (l *Loop) Remote(ctx context.Context, due Due, options RemoteOptions) error {
	c := l.c
	l.mu.Lock()
	if l.remoting || (due == nil && c.Now()-l.lastRemote < RemotePollMS) {
		l.mu.Unlock()
		return nil
	}
	l.remoting = true
	if due == nil {
		l.lastRemote = c.Now()
	}
	l.mu.Unlock()
	defer l.done(&l.remoting)
	if err := l.duties(ctx); err != nil {
		return err
	}
	if !options.Cleanup {
		// Benchmark comparisons start their next replay only while no request work of the project is in flight;
		// each replay's outcome is recorded again on the next pass.
		c.LogUnrecorded("benchmarks", l.s.Benchmarks.Advance(ctx, nil), platform.LogKeys{})
		pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", nil)
		if err != nil {
			return err
		}
		for _, pull := range pulls {
			if pull.Value.Remote.State == cstore.RemotePullStateMerged || (due != nil && !due[pull.Value.ProjectID]) {
				continue
			}
			// Persisted operation receipts remain available; remote uncertainty never triggers a blind write.
			c.LogUnrecorded("pull_reconciliation", l.reconcile(ctx, pull), platform.LogKeys{ProjectID: pull.Value.ProjectID})
		}
	}
	if options.Heads && due != nil {
		return l.heads(ctx, due)
	}
	return nil
}

// duties read back, in every project, what a write whose answer was unclear left, and withdraw again the merge
// queues of projects that are not active and what a processing mode no longer allows.
func (l *Loop) duties(ctx context.Context) error {
	c := l.c
	// Publications are settled from their receipts, whatever the run shows: a write sent just before a restart,
	// or confirmed but not yet recorded, is read back without being sent again.
	operations, err := listRecords[cstore.Operation](ctx, c, "operations", nil)
	if err != nil {
		return err
	}
	var publications []*cstore.Operation
	var targets []string
	for _, operation := range values(operations) {
		if operation.Kind == cstore.Publish && (sent(operation) || operation.State == cstore.OperationStateConfirmed) {
			publications = append(publications, operation)
			if !slices.Contains(targets, operation.TargetID) {
				targets = append(targets, operation.TargetID)
			}
		}
	}
	for _, id := range targets {
		if err := l.settlePublication(ctx, id, publications); err != nil {
			return err
		}
	}
	// Integration and CI repair commits are settled from their receipts the same way, whatever their pull request,
	// its landing or the project's processing mode show now: one whose answer and first read were lost, or whose
	// confirmed head was never recorded, is read again — never sent again — until its head is recorded as Milo's
	// or an administrator settles it. Read-only reconciliation retains uncertain receipts.
	pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", nil)
	if err != nil {
		return err
	}
	recorded := map[string]*cstore.PullsClass{}
	for _, pull := range values(pulls) {
		recorded[pull.ID] = pull
	}
	if operations, err = listRecords[cstore.Operation](ctx, c, "operations", nil); err != nil {
		return err
	}
	for _, operation := range values(operations) {
		if !deliveryhandler.UnsettledCommit(operation, recorded[operation.TargetID], float64(c.Now())) {
			continue
		}
		err := l.asAdmin(ctx, operation.ProjectID, func(admin *cstore.User) error {
			_, err := l.s.Delivery.SettleCommit(ctx, admin, operation.ProjectID, operation.ID)
			return err
		})
		if err != nil {
			return err
		}
	}
	// An uncertain cancellation is reconciled by reads, never blindly resent.
	if operations, err = listRecords[cstore.Operation](ctx, c, "operations", nil); err != nil {
		return err
	}
	for _, operation := range values(operations) {
		if operation.Kind != cstore.CancelMerge || !sent(operation) {
			continue
		}
		err := l.asAdmin(ctx, operation.ProjectID, func(admin *cstore.User) error {
			return l.s.Automation.CancelQueued(ctx, admin, operation.ProjectID, operation.TargetID)
		})
		if err != nil {
			return err
		}
	}
	if err := l.stopQueues(ctx); err != nil {
		return err
	}
	// What a processing mode no longer allows stays withdrawn from every pull request Milo records it on, also
	// one tier processing below skips: a failed withdrawal is admitted again, an unclear one read back. A tier
	// write whose answer was lost is read back first, in every mode, so what it left is withdrawn as well, and one
	// that left nothing is settled before tier processing below sends it again.
	if pulls, err = listRecords[cstore.PullsClass](ctx, c, "pulls", nil); err != nil {
		return err
	}
	open := map[string]bool{}
	var projectIDs []string
	add := func(id string) {
		if !slices.Contains(projectIDs, id) {
			projectIDs = append(projectIDs, id)
		}
	}
	for _, pull := range values(pulls) {
		if pull.Remote.State != cstore.RemotePullStateMerged {
			open[pull.ID] = true
		}
		if reviewdomain.HoldsTierWrites(pull) {
			add(pull.ProjectID)
		}
	}
	if operations, err = listRecords[cstore.Operation](ctx, c, "operations", nil); err != nil {
		return err
	}
	for _, operation := range values(operations) {
		if open[operation.TargetID] && reviewhandler.UnsettledTierWrite(operation, float64(c.Now())) {
			add(operation.ProjectID)
		}
	}
	for _, projectID := range projectIDs {
		// Each withdrawal keeps its receipt; the next pass tries again.
		err := l.asAdmin(ctx, projectID, func(admin *cstore.User) error {
			return l.s.Automation.WithdrawAllDisallowed(ctx, admin, projectID)
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// settlePublication reads back the publication of the run id whose receipt is unclear or confirmed without its
// result recorded. An initialization publication is read back until its candidate baseline links the pull
// request it made, and an improvement batch's commit whose answer was lost the same way, whatever its pull request
// shows now, once no invocation can still be sending it; nothing of the batch is sent from here. Read-only
// reconciliation retains uncertain receipts.
func (l *Loop) settlePublication(ctx context.Context, id string, publications []*cstore.Operation) error {
	c := l.c
	stored, err := getRecord[cstore.RunsClass](ctx, c, "runs", id)
	if err != nil {
		return err
	}
	var run *cstore.RunsClass
	if stored != nil {
		run = stored.Value
	}
	if run != nil && run.Kind == cstore.RunKindBaseline {
		if text(run.ResultID) == "" {
			return nil
		}
		baseline, err := getRecord[cstore.Baseline](ctx, c, "baselines", *run.ResultID)
		if err != nil || baseline == nil || baseline.Value.Status != cstore.BaselineStatusCandidate {
			return err
		}
		return l.asAdmin(ctx, run.ProjectID, func(admin *cstore.User) error {
			_, err := l.s.Delivery.SettleBaseline(ctx, admin, run.ProjectID, baseline.Value.ID)
			return err
		})
	}
	unsettled := slices.ContainsFunc(publications, func(operation *cstore.Operation) bool {
		return operation.TargetID == id && sent(operation)
	})
	if run != nil && factoryloopdomain.IsImprovementRun(run) {
		if !unsettled {
			return nil
		}
		return l.asAdmin(ctx, run.ProjectID, func(admin *cstore.User) error {
			_, err := l.s.Delivery.SettleImprovement(ctx, admin, run.ProjectID, run.ID)
			return err
		})
	}
	if run == nil || run.Kind != cstore.RunKindChange || l.s.Delivery.Publishing(run.ID) {
		return nil
	}
	if !unsettled && run.ResultID != nil {
		return nil
	}
	return l.asAdmin(ctx, run.ProjectID, func(admin *cstore.User) error {
		_, err := l.s.Delivery.SettleRun(ctx, admin, run.ProjectID, run.ID)
		return err
	})
}

// stopQueues withdraws again, for a project that is not active, the provider merge queue Milo started for each of
// its open pull requests — a cancellation that failed is tried again — and reads back what the provider did with
// it, until the provider shows it gone. A project that is not active starts nothing else. Each pull request
// records an unclear cancellation; the next tick tries again.
func (l *Loop) stopQueues(ctx context.Context) error {
	c := l.c
	operations, err := listRecords[cstore.Operation](ctx, c, "operations", nil)
	if err != nil {
		return err
	}
	pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", nil)
	if err != nil {
		return err
	}
	var order []string
	queued := map[string]map[string]bool{}
	for _, pull := range values(pulls) {
		if pull.Remote.State != cstore.Open {
			continue
		}
		project, err := getRecord[cstore.Project](ctx, c, "projects", pull.ProjectID)
		if err != nil {
			return err
		}
		if project == nil || project.Value.Status == cstore.ProjectStatusActive {
			continue
		}
		admitted, unclear := false, false
		for _, operation := range values(operations) {
			if operation.TargetID != pull.ID {
				continue
			}
			admitted = admitted || (operation.Kind == cstore.Merge && operation.TransmissionStarted)
			unclear = unclear || ((operation.Kind == cstore.Merge || operation.Kind == cstore.CancelMerge) && sent(operation))
		}
		if !admitted || (!pull.Remote.MergeQueued && !unclear) {
			continue
		}
		id := project.Value.ID
		if queued[id] == nil {
			queued[id] = map[string]bool{}
			order = append(order, id)
		}
		queued[id][pull.ID] = true
	}
	for _, projectID := range order {
		err := l.asAdmin(ctx, projectID, func(admin *cstore.User) error {
			return l.s.Automation.StopQueued(ctx, admin, projectID, queued[projectID])
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// rereadClosed reports whether Milo still reads pull once it is recorded closed: a pull request of a request's
// change on a provider where a person may reopen it, which Milo then reconciles again, its tier approvals and a
// person's merge of it included. A closed CodeCommit pull request stays closed — the provider moves a status only
// from OPEN to OPEN or CLOSED, or from CLOSED to CLOSED — so it is never read again. One a later pull request of
// the same logical change superseded is read as well, and the read records only its end (see
// deliveryhandler.Delivery.Refresh): one a person reopens stays closed in Milo's record and never becomes Milo's
// open pull request of it again beside the later one, while a person's merge of it is recorded with who made it.
func (l *Loop) rereadClosed(ctx context.Context, pull *cstore.PullsClass) (bool, error) {
	if pull.Remote.State != cstore.RemotePullStateClosed {
		return false, nil
	}
	project, err := getRecord[cstore.Project](ctx, l.c, "projects", pull.ProjectID)
	if err != nil || project == nil || project.Value.Connection.Provider == cstore.Codecommit {
		return false, err
	}
	run, err := getRecord[cstore.RunsClass](ctx, l.c, "runs", pull.RunID)
	if err != nil || run == nil {
		return false, err
	}
	return run.Value.Kind == cstore.RunKindChange && text(run.Value.RequestID) != "", nil
}

// reconcile reads one pull request that is not merged again and processes it as its processing mode allows:
// classified, merged and landed in apply mode under an enabled administrator, its provider merge queue withdrawn
// once the change no longer stands. A pull request that stays closed gets nothing more; one the read found merged
// has its merge recorded.
func (l *Loop) reconcile(ctx context.Context, pull *Pull) error {
	c := l.c
	closed := pull.Value.Remote.State != cstore.Open
	if closed {
		reread, err := l.rereadClosed(ctx, pull.Value)
		if err != nil || !reread {
			return err
		}
	}
	run, err := requireRecord[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return err
	}
	stored, err := requireRecord[cstore.Project](ctx, c, "projects", pull.Value.ProjectID)
	if err != nil {
		return err
	}
	project := stored.Value
	// A project that is not active had its merge queues withdrawn and gets nothing else.
	if project.Status != cstore.ProjectStatusActive {
		return nil
	}
	admin, err := c.Administrator(ctx, pull.Value.ProjectID)
	if err != nil {
		return err
	}
	// Whoever may reconcile it (see automation.Automation.Reconciler); it shows why nothing goes on otherwise.
	user, err := l.s.Automation.Reconciler(ctx, pull)
	if err != nil || user == nil {
		return err
	}
	current, err := l.s.Delivery.Refresh(ctx, user, pull.Value.ProjectID, pull.Value.ID)
	if err != nil {
		return err
	}
	if closed && current.Value.Remote.State != cstore.Open {
		return nil
	}
	applying := reviewtier.ReviewMode(project) == cstore.Apply
	if current.Value.Remote.MergeQueued {
		stop, err := l.stopsMerge(ctx, applying, run.Value, current)
		if err != nil {
			return err
		}
		if stop {
			if admin == nil {
				return nil
			}
			if err := l.s.Automation.CancelQueued(ctx, admin, project.ID, pull.Value.ID); err != nil {
				return err
			}
		}
	}
	// Tier processing is idempotent: it reviews only a changed state and writes only differences.
	classified, err := l.s.Automation.Classify(ctx, user, pull.Value.ProjectID, pull.Value.ID)
	if err != nil {
		return err
	}
	// Without an enabled administrator Milo neither merges nor lands it, and shows why.
	if err := l.s.Automation.ShowAdministered(ctx, pull.Value.ID, applying && admin == nil); err != nil {
		return err
	}
	if applying && admin != nil && classified.Value.Remote.State == cstore.Open {
		if judgment, ok := classified.Value.TierJudgment.Get(); ok && judgment.Status == cstore.Judged {
			_, _ = l.s.Automation.Merge(ctx, admin, project.ID, pull.Value.ID)
		}
	}
	// In apply mode Milo also lands the pull request: it re-runs failed required CI once per head and integrates a
	// target that moved. A refused or unclear step leaves the pull request as it was.
	if applying && admin != nil {
		latest, err := requireRecord[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		if latest.Value.Remote.State == cstore.Open {
			return l.s.Landing.Consider(ctx, admin, project, latest)
		}
	}
	return nil
}

// stopsMerge reports whether a merge Milo queued stops: outside apply, once the run's cancellation was asked,
// once the request no longer stands behind the change (held, cancelled, replaced, analysed again or awaiting
// confirmation) or once the judgment it rested on no longer holds.
func (l *Loop) stopsMerge(ctx context.Context, applying bool, run *cstore.RunsClass, current *Pull) (bool, error) {
	if !applying || run.CancelRequested {
		return true, nil
	}
	stops, err := deliveryhandler.PullWorkStops(ctx, l.c.Store, l.s.TicketWaits, run, false)
	if err != nil || len(stops) > 0 {
		return len(stops) > 0, err
	}
	if text(current.Value.MergeOperationKey) == "" {
		return false, nil
	}
	judged, err := l.s.Automation.IsCurrent(ctx, current)
	return !judged, err
}

// heads keeps, at every scheduled pass, the hold of each open pull request of an active CodeCommit project in
// apply mode that due leaves out: it is read again, and one whose head moved since it was recorded, or whose
// current head is neither judged nor held (see automation.Automation.Unheld) — a head another read recorded first,
// a pull request's first head, a hold the provider refused or whose answer was lost — gets tier processing (see
// automation.Automation.Classify), which holds that head to the high tier's approvals until it is judged and
// settles a hold write left unclear by reading it back. A judged head whose recorded rule is not the one its
// judgment sets (see automation.Automation.Unruled) — a raise or withdrawal of its floor whose tier processing
// failed, a judged rule the provider refused — gets tier processing as well, which writes that rule. A held head,
// or a judged one with its judgment's rule, gets nothing more: the rest of its reconciliation waits for its
// project's tick. In every other active project, a tier shown on the provider whose judgment is gone (see
// automation.Automation.Voided) is withdrawn at this pass as well. The project's next tick reconciles a pull
// request whose read failed as ever.
func (l *Loop) heads(ctx context.Context, due Due) error {
	pulls, err := listRecords[cstore.PullsClass](ctx, l.c, "pulls", nil)
	if err != nil {
		return err
	}
	for _, pull := range pulls {
		if pull.Value.Remote.State != cstore.Open || due[pull.Value.ProjectID] {
			continue
		}
		l.c.LogUnrecorded("pull_head", l.head(ctx, pull), platform.LogKeys{ProjectID: pull.Value.ProjectID})
	}
	return nil
}

func (l *Loop) head(ctx context.Context, pull *Pull) error {
	stored, err := requireRecord[cstore.Project](ctx, l.c, "projects", pull.Value.ProjectID)
	if err != nil {
		return err
	}
	project := stored.Value
	automation := l.s.Automation
	if project.Status != cstore.ProjectStatusActive || !reviewtier.AppliesOnCodeCommit(project) {
		voided, err := automation.Voided(ctx, pull, project)
		if err != nil || !voided {
			return err
		}
		user, err := automation.Reconciler(ctx, pull)
		if err != nil || user == nil {
			return err
		}
		return automation.WithdrawVoided(ctx, user, pull.Value.ProjectID, pull.Value.ID)
	}
	user, err := automation.Reconciler(ctx, pull)
	if err != nil || user == nil {
		return err
	}
	current, err := l.s.Delivery.Refresh(ctx, user, pull.Value.ProjectID, pull.Value.ID)
	if err != nil {
		return err
	}
	if current.Value.Remote.State != cstore.Open {
		return nil
	}
	process := current.Value.Remote.HeadSHA != pull.Value.Remote.HeadSHA
	for _, check := range []func() (bool, error){
		func() (bool, error) { return automation.Unheld(ctx, current, nil, nil) },
		func() (bool, error) { return automation.Unruled(ctx, current, project, nil) },
		func() (bool, error) { return automation.Voided(ctx, current, project) },
	} {
		if process {
			break
		}
		if process, err = check(); err != nil {
			return err
		}
	}
	if !process {
		return nil
	}
	_, err = automation.Classify(ctx, user, pull.Value.ProjectID, pull.Value.ID)
	return err
}
