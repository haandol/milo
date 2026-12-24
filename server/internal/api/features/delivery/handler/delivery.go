package deliveryhandler

import (
	"context"
	"slices"
	"sync"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// FrozenDecisions is the part of the projects feature's approval rules a publication checks right before it
// is sent (see projectshandler.Approvals).
type FrozenDecisions interface {
	// AssertFrozenDecisions fails with conflict unless the run's decisions, approved as they are now, are still
	// exactly the revisions it froze.
	AssertFrozenDecisions(ctx context.Context, run *cstore.RunsClass) error
}

// flight is one publication or read-back of a run in progress here, which concurrent calls for the run join.
type flight struct {
	done chan struct{}
	pull *Pull
	err  error
}

// Delivery delivers checked work as the work branch and pull request of its logical change. Before anything is
// sent, the current authority, project state, basis, baseline and approvals are checked again. Once a
// publication was submitted, a repeated call only reads the remote state back and records what it finds: a
// write whose response was lost is never sent again.
type Delivery struct {
	ctx       *platform.Context
	actions   *projectshandler.Actions
	approvals FrozenDecisions
	tickets   TicketWaits

	mu sync.Mutex
	// inflight are the publications of runs in progress here; reads the read-backs of change runs' publications
	// (see SettleRun).
	inflight map[string]*flight
	reads    map[string]*flight

	// ReleaseTierLabel removes the tier label Milo applied for an earlier diff once a new diff replaces it, so
	// the label never stands for unreviewed code. Composed by the service wiring, which owns review tiers; nil
	// leaves the label to the next tier processing.
	ReleaseTierLabel func(ctx context.Context, actor *cstore.User, pull *Pull) error
	// OnEnded observes, once its write committed, a run that recording its publication ended: one that waited
	// for its publication, after a first one that failed, stayed unclear or was interrupted by a restart, and
	// that the recorded publication completes or cancels. Observation only: it never fails the delivery.
	OnEnded func(run *Run)
	// OnMerged follows an observed merge, for example by keeping its executed scenarios as evaluation cases;
	// first is true only for the observation that recorded the merge. A failure here never changes the
	// recorded remote state and is retried on restart.
	OnMerged func(ctx context.Context, pull *Pull, first bool) error
	// OnFlaky observes, once its write committed, the flaky CI records a read added to the pull request (see
	// ObservedFlaky), for example to count them. Observation only: it never fails the read.
	OnFlaky func(pull *Pull, added int)
}

// NewDelivery returns the delivery service of the context with the projects feature's approval rules and the
// tickets feature's ticket waits.
func NewDelivery(c *platform.Context, approvals FrozenDecisions, tickets TicketWaits) *Delivery {
	return &Delivery{ctx: c, actions: projectshandler.NewActions(c), approvals: approvals, tickets: tickets,
		inflight: map[string]*flight{}, reads: map[string]*flight{}}
}

// credential is the project's source credential as the source port takes it.
func (d *Delivery) credential(ctx context.Context, project *cstore.Project) (sourceport.Credential, error) {
	credential, err := d.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return sourceport.Credential{}, err
	}
	return platform.SourceCredential(credential), nil
}

func target(project *cstore.Project) sourceport.Target {
	return sourceport.Target{SourceConnection: project.Connection}
}

func (d *Delivery) now() int64 { return d.ctx.Now() }

// guard checks the current authority, run state, basis, baseline and approvals immediately before a
// publication. Code work is published, even as a draft, only while its request still stands behind the change,
// by the same judgement as Milo's other work on its pull request (see PullWorkStops): not cancelled; not split
// or done (not_ready), since a split parent delivers nothing of its own and its subtasks carry the work; on a
// confirmed parent revision and still holding the very analysis the change was made under (conflict). An
// ordinary (non-draft) pull request also needs the request to be ready: while it waits for analysis or decision
// confirmation under that same analysis, only a draft for manual review can be published. Neither a ticket
// hold nor a newer input revision stops it (see PublicationContinues); only the hold of a ticket whose content
// is reviewed again because its review label was taken off does. An improvement batch that ended is presented
// no more (cancelled); as this runs in the transaction that admits each write, an end recorded first refuses
// the write, and a write admitted first keeps the end refused until its outcome is settled.
func (d *Delivery) guard(ctx context.Context, actor *cstore.User, run *cstore.RunsClass, draft bool) error {
	c := d.ctx
	var request *cstore.WorkRequest
	if run.RequestID != nil && *run.RequestID != "" {
		stored, err := deliveryrecords.Require[cstore.WorkRequest](ctx, c, "requests", *run.RequestID)
		if err != nil {
			return err
		}
		request = stored.Value
		if err := check(request.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return err
		}
		if run.Kind == cstore.RunKindChange {
			if err := check(request.State != cstore.Split && request.State != cstore.WorkRequestStateDone, domain.NotReady); err != nil {
				return err
			}
			if !draft {
				if err := check(request.State == cstore.Ready, domain.NotReady); err != nil {
					return err
				}
			}
			stops, err := PullWorkStops(ctx, c.Store, d.tickets, run, draft)
			if err != nil {
				return err
			}
			for _, stop := range stops {
				if !slices.Contains(PublicationContinues, stop) {
					return fail(domain.Conflict)
				}
			}
		}
	}
	var project *cstore.Project
	var err error
	if request != nil {
		stored, err := deliveryrecords.Require[cstore.WorkRequest](ctx, c, "requests", *run.RequestID)
		if err != nil {
			return err
		}
		project, err = c.OwnRequest(ctx, actor.ID, stored.Value)
		if err != nil {
			return err
		}
	} else if project, err = c.Project(ctx, actor.ID, run.ProjectID, cstore.Admin); err != nil {
		return err
	}
	if err := c.Active(project); err != nil {
		return err
	}
	current, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.ID)
	if err != nil {
		return err
	}
	if err := check(!current.Value.CancelRequested && current.Value.Stage != "termination_unknown", domain.Cancelled); err != nil {
		return err
	}
	if err := check(current.Value.Improvement == nil || current.Value.Improvement.Ended == nil, domain.Cancelled); err != nil {
		return err
	}
	basis, err := c.RunBasis(ctx, project, current.Value)
	if err != nil {
		return err
	}
	if err := check(current.Value.Basis == basis, domain.Conflict); err != nil {
		return err
	}
	if current.Value.Kind != cstore.RunKindBaseline {
		adopted := false
		if project.BaselineID != nil && *project.BaselineID != "" {
			baseline, err := deliveryrecords.Require[cstore.Baseline](ctx, c, "baselines", *project.BaselineID)
			if err != nil {
				return err
			}
			adopted = baseline.Value.Status == cstore.BaselineStatusAdopted
		}
		if err := check(adopted, domain.NotReady); err != nil {
			return err
		}
	}
	if current.Value.Kind == cstore.RunKindChange {
		return d.approvals.AssertFrozenDecisions(ctx, current.Value)
	}
	return nil
}

// Publishing reports whether this service is publishing the run, or reading its publication back, right now;
// its receipt is then not yet settled.
func (d *Delivery) Publishing(runID string) bool {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.inflight[runID] != nil || d.reads[runID] != nil
}

// join runs work as the flight of runID, or waits for the flight of the run already in progress here: in
// inflight, or with also (non-nil) in also's flights too. A new flight is registered in into.
func (d *Delivery) join(ctx context.Context, into, also map[string]*flight, runID string, work func() (*Pull, error)) (*Pull, error) {
	d.mu.Lock()
	pending := d.inflight[runID]
	if pending == nil && also != nil {
		pending = also[runID]
	}
	if pending != nil {
		d.mu.Unlock()
		select {
		case <-pending.done:
			return pending.pull, pending.err
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	current := &flight{done: make(chan struct{})}
	into[runID] = current
	d.mu.Unlock()
	defer func() {
		d.mu.Lock()
		delete(into, runID)
		d.mu.Unlock()
		close(current.done)
	}()
	current.pull, current.err = work()
	return current.pull, current.err
}

// merged follows an observed merge (see OnMerged); its failure changes nothing here.
func (d *Delivery) merged(ctx context.Context, pull *Pull, first bool) {
	if d.OnMerged != nil {
		_ = d.OnMerged(ctx, pull, first)
	}
}

// observeEnds counts, once each, the runs a committed delivery write ended (see OnEnded).
func (d *Delivery) observeEnds(runs []*Run) {
	for _, run := range runs {
		func() {
			// Observation never changes the work it describes.
			defer func() { _ = recover() }()
			if d.OnEnded != nil {
				d.OnEnded(run)
			}
		}()
	}
}

// releaseTierLabel removes the tier label of an earlier diff from the pull request; a failure leaves the
// label recorded, so the next tier processing of the new diff removes or replaces it.
func (d *Delivery) releaseTierLabel(ctx context.Context, actor *cstore.User, pull *Pull) {
	if jsjson.Truthy(member(pull.Object, "tierLabel")) && d.ReleaseTierLabel != nil {
		_ = d.ReleaseTierLabel(ctx, actor, pull)
	}
}
