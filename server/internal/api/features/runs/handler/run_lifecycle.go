package runshandler

import (
	"context"
	"encoding/json"
	"slices"

	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Cancel records the cancellation asked for by an actor with current authority over the run (see
// runAuthority): the request owner for request work, an administrator for project preparation, and for model
// generation an administrator or designated domain expert who also owns its request, at the revision the actor
// saw. Queued work, work waiting for a free worker or for the user, and work waiting for an external result end
// at once and free their place. Running work stays running in stage stopping until it ends, or until it is
// marked as having an unconfirmed end 30 seconds after this record. Work whose end or usage is already
// unconfirmed (unknown) keeps that state, its place and its repository write reservation; cancelling it only
// records the request, so it can be neither resumed nor published nor replaced by new work until its end and
// usage are confirmed. Finished work cannot be cancelled (conflict). Work this record ends counts as finished
// once, here; running work counts when its execution stops. The answer is the run as stored.
func (r *Runs) Cancel(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error) {
	c := r.ctx
	var result *runRecord
	err := c.Write(ctx, actor.ID, projectID, "run.cancelled", id, func(ctx context.Context) error {
		run, err := r.requireRun(ctx, id)
		if err != nil {
			return err
		}
		if err := check(run.value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		if _, err := r.runAuthority(ctx, actor, run); err != nil {
			return err
		}
		if err := check(run.value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		if err := check(!domain.RunEnded(run.value.Status), domain.Conflict); err != nil {
			return err
		}
		// A stop the request's hold recorded becomes the person's own: the work no longer resumes with it.
		if run.value.Status == cstore.RunStatusUnknown && run.value.CancelRequested && (run.value.StoppedByHold == nil || !*run.value.StoppedByHold) {
			result = run
			return nil
		}
		updated := requestshandler.CancellationRequested(requestshandler.Run{Value: run.value, Object: run.object}, c.Now())
		if run.value.Status != cstore.RunStatusUnknown {
			if run.value.Status == cstore.RunStatusRunning {
				updated.Set("status", string(cstore.RunStatusRunning)).Set("stage", "stopping")
			} else {
				updated.Set("status", string(cstore.RunStatusCancelled)).Set("stage", "cancelled")
			}
		}
		result, err = r.putRun(ctx, updated.Set("updatedAt", r.nowMS()), revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	if work := r.runningWork(id); work != nil {
		work.abort(&Stop{Since: StopSince(result.value, r.nowMS())})
	}
	// Work parked for a worker ends here too: its execution's stop adds its span, not a second end.
	r.observeEnds([]*runRecord{result})
	if err := reviewhandler.SyncReviewTargets(ctx, c, &projectID); err != nil {
		return nil, err
	}
	return result.raw(), nil
}

// Resume queues stopped work again under the resuming actor's current authority (see runAuthority), source
// version, basis and remaining allowance, at the revision the actor saw. Code work resumes only while its request
// is ready: work that returned the request to analysis or decision confirmation, for example by changing files
// outside the approved scope, waits until that confirmation makes the request ready again. Code work whose
// publication outcome is still unknown is not resumed (outcome_unknown): its changes stay as they were submitted
// until reading the provider settles that write. Work on a source version the branch has moved away from is
// refused with conflict, and a ready request then returns to confirmation against the current source, so it
// does not keep advertising work that can no longer run. Analysis resumes only once its baseline's model
// re-evaluation is no longer pending, as when it is first queued. Work whose end or usage is unconfirmed cannot
// be resumed. The decomposition rules of admission apply as well (see Enqueue). The answer is the run as stored.
func (r *Runs) Resume(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error) {
	c := r.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return nil, err
	}
	target, err := r.requireRun(ctx, id)
	if err != nil {
		return nil, err
	}
	if err := check(target.value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	initial, err := r.runAuthority(ctx, actor, target)
	if err != nil {
		return nil, err
	}
	if err := check(slices.Contains(platform.ActiveSourceProviders, initial.Connection.Provider), domain.NotReady); err != nil {
		return nil, err
	}
	source, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	run, err := r.resuming(ctx, actor, projectID, id, revision, source)
	if err == nil {
		return run.raw(), nil
	}
	if codeOf(err) == domain.Conflict && target.value.RequestID != nil && *target.value.RequestID != "" &&
		target.value.Kind != cstore.RunKindReview && source.BranchSHA != target.value.SourceSHA {
		confirmed := c.Store.Atomic(ctx, func(ctx context.Context) error {
			if err := c.CheckControl(ctx); err != nil {
				return err
			}
			request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *target.value.RequestID)
			if err != nil {
				return err
			}
			_, err = requestshandler.RequirePremiseConfirmation(ctx, c, ticketshandler.Reviews{Ctx: c}, request.value, actor.ID, source.BranchSHA, nil)
			return err
		})
		if confirmed != nil {
			return nil, confirmed
		}
	}
	return nil, err
}

// resuming is Resume once the source version is read: the audited write that queues the stopped run again.
func (r *Runs) resuming(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, source *sourceport.ProbeResult) (*runRecord, error) {
	return r.queueing(ctx, actor, projectID, "run.resumed", id, func(ctx context.Context, ended *[]*runRecord) (*runRecord, error) {
		return r.resumed(ctx, actor, projectID, id, revision, source, ended)
	})
}

func (r *Runs) resumed(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, source *sourceport.ProbeResult,
	ended *[]*runRecord) (*runRecord, error) {
	c := r.ctx
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return nil, err
	}
	if err := check(run.value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	// A pull request review or re-check is started again only by its review-tier processing.
	if err := check(!reviewtier.IsPullTask(run.value.Kind), domain.NotReady); err != nil {
		return nil, err
	}
	if run.value.RequestID != nil && *run.value.RequestID != "" {
		request, err := requireEntry[cstore.WorkRequest](ctx, c, "requests", *run.value.RequestID)
		if err != nil {
			return nil, err
		}
		if err := check(request.value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return nil, err
		}
		// Resuming starts execution again, so a replaced input revision cannot be resumed.
		if run.value.Kind != cstore.RunKindReview {
			successor, err := requestshandler.SuccessorRevision(ctx, c.Store, request.value)
			if err != nil {
				return nil, err
			}
			if err := check(successor == nil, domain.Conflict); err != nil {
				return nil, err
			}
		}
		if run.value.Kind == cstore.RunKindChange {
			if err := check(request.value.State == cstore.Ready, domain.NotReady); err != nil {
				return nil, err
			}
		}
		// Held work resumes when its ticket is back, through the hold's release.
		waits, err := ticketshandler.WaitsForTicket(ctx, c.Store, request.value)
		if err != nil {
			return nil, err
		}
		if err := check(!waits, domain.NotReady); err != nil {
			return nil, err
		}
		if err := RefuseByDecomposition(ctx, c, request.value, string(run.value.Kind), false); err != nil {
			return nil, err
		}
	}
	project, err := r.runAuthority(ctx, actor, run)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	if err := check(run.value.Revision == revision, domain.Conflict); err != nil {
		return nil, err
	}
	status := run.value.Status
	if err := check(status == cstore.RunStatusCancelled || status == cstore.RunStatusFailed || status == cstore.AwaitingUser,
		domain.NotReady); err != nil {
		return nil, err
	}
	if run.value.Kind == cstore.RunKindOntology {
		if err := check(project.OntologyEnabled, domain.NotReady); err != nil {
			return nil, err
		}
	}
	if run.value.Kind == cstore.RunKindChange {
		operations, err := list[cstore.Operation](ctx, c, "operations", &projectID)
		if err != nil {
			return nil, err
		}
		for _, operation := range operations {
			sent := operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown
			if err := check(!(operation.Kind == cstore.Publish && operation.TargetID == run.value.ID && sent),
				domain.OutcomeUnknown); err != nil {
				return nil, err
			}
		}
	}
	runs, err := r.listRuns(ctx, &run.value.ProjectID)
	if err != nil {
		return nil, err
	}
	usedUp, err := budget.AllowanceUsedUp(runValues(runs), run.value, r.nowMS())
	if err != nil {
		return nil, err
	}
	if err := check(!usedUp, domain.BudgetExhausted); err != nil {
		return nil, err
	}
	projectRuns, err := r.listRuns(ctx, &projectID)
	if err != nil {
		return nil, err
	}
	allowance := budget.RunBudget(run.value).ID
	for _, other := range projectRuns {
		status := other.value.Status
		if err := check(!(other.value.ID != run.value.ID && budget.RunBudget(other.value).ID == allowance &&
			(status == cstore.RunStatusQueued || status == cstore.RunStatusRunning || status == cstore.RunStatusUnknown)), domain.NotReady); err != nil {
			return nil, err
		}
	}
	same := run.value.Kind == cstore.RunKindReview || source.BranchSHA == run.value.SourceSHA
	if same {
		basis, err := c.RunBasis(ctx, project, run.value)
		if err != nil {
			return nil, err
		}
		same = run.value.Basis == basis
	}
	if err := check(same, domain.Conflict); err != nil {
		return nil, err
	}
	if run.value.Kind == cstore.RunKindChange {
		if err := r.approvals.AssertFrozenDecisions(ctx, run.value); err != nil {
			return nil, err
		}
	}
	if run.value.Kind == cstore.RunKindAnalysis && project.BaselineID != nil && *project.BaselineID != "" {
		baseline, err := getEntry[cstore.Baseline](ctx, c, "baselines", *project.BaselineID)
		if err != nil {
			return nil, err
		}
		if baseline != nil {
			waits, err := r.awaitsReevaluation(ctx, project, baseline.value, source, ended)
			if err != nil {
				return nil, err
			}
			if waits {
				return nil, nil
			}
		}
	}
	if run.value.Kind == cstore.RunKindReview && run.value.ReviewID != nil && *run.value.ReviewID != "" {
		review, err := requireEntry[cstore.Review](ctx, c, "reviews", *run.value.ReviewID)
		if err != nil {
			return nil, err
		}
		if err := reviewhandler.AssertReviewAdmission(ctx, c, actor.ID, review.value); err != nil {
			return nil, err
		}
		if err := check(review.value.RunID != nil && *review.value.RunID == run.value.ID && run.value.ReviewGeneration != nil &&
			review.value.Generation == *run.value.ReviewGeneration, domain.Conflict); err != nil {
			return nil, err
		}
		queued := review.object.Clone().Set("status", "queued").Set("reason", nil).Set("updatedAt", r.nowMS())
		if _, err := c.Store.Put(ctx, "reviews", jsjson.MustStringify(queued), int64(review.value.Revision)); err != nil {
			return nil, err
		}
	}
	resumedBy := append(slices.Clone(run.value.ResumedBy), actor.ID)
	return r.putRun(ctx, run.object.Clone().Set("actorId", actor.ID).Set("resumedBy", stringList(resumedBy)).
		Set("status", string(cstore.RunStatusQueued)).Set("stage", "queued").Set("reason", nil).Set("cancelRequested", false).
		Set("cancelRequestedAt", nil).Set("stoppedByHold", false).
		// Resumed work waits for an ordinary claim: a conductor still waiting for the stopped work's retry no
		// longer advances it, and the stop ended that run of consecutive infrastructure failures.
		Set("conductor", nil).Set("retry", nil).
		// An administrator's settlement concerned the end it settled, not the resumed execution; so did a
		// template error, and the resumed execution renders its instructions again.
		Set("settlement", nil).Set("templateError", nil).Set("updatedAt", r.nowMS()), revision)
}

// Interrupt stops this process's execution of a run whose cancellation is recorded; its grace counts from the
// record.
func (r *Runs) Interrupt(ctx context.Context, id string) error {
	work := r.runningWork(id)
	if work == nil {
		return nil
	}
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return err
	}
	if run.value.CancelRequested {
		work.abort(&Stop{Since: StopSince(run.value, r.nowMS())})
	}
	return nil
}

// ResumeHeld resumes a run its request's hold stopped, once the hold is released, under the authority of the
// person whose work it is. The usual resume checks apply: current authority, the same source version and basis
// and the remaining allowance, so the run continues with its rounds, active time, branch and pull request. Work
// that is not held, and a pull request task its pull request's processing admits again instead, answers nil.
func (r *Runs) ResumeHeld(ctx context.Context, id string) (json.RawMessage, error) {
	run, err := r.requireRun(ctx, id)
	if err != nil {
		return nil, err
	}
	if run.value.Status != cstore.RunStatusCancelled || run.value.Stage != "held" || reviewtier.IsPullTask(run.value.Kind) {
		return nil, nil
	}
	actor, err := r.ctx.User(ctx, run.value.ActorID)
	if err != nil {
		return nil, err
	}
	return r.Resume(ctx, actor, run.value.ProjectID, id, run.value.Revision)
}

// ContinueReleased continues held work whose end was established only after its request's hold was released:
// the release found it still stopping or with its end unconfirmed, so it resumes now, as the release would have
// resumed it. Work that cannot resume now, or whose state cannot be read now, stays visible as held work for its
// owner.
func (r *Runs) ContinueReleased(ctx context.Context, id string) {
	run, err := r.getRun(ctx, id)
	if err != nil || run == nil || run.value.RequestID == nil || *run.value.RequestID == "" || run.value.Status != cstore.RunStatusCancelled ||
		run.value.Stage != "held" || reviewtier.IsPullTask(run.value.Kind) {
		return
	}
	request, err := getEntry[cstore.WorkRequest](ctx, r.ctx, "requests", *run.value.RequestID)
	if err != nil || request == nil {
		return
	}
	if waits, err := ticketshandler.WaitsForTicket(ctx, r.ctx.Store, request.value); err != nil || waits {
		return
	}
	// The owner sees the held work and may resume it.
	_, _ = r.ResumeHeld(ctx, id)
}

// InterruptProject stops every execution this process runs for the project; each one's grace counts from its
// recorded cancellation, or from now.
func (r *Runs) InterruptProject(ctx context.Context, projectID string) error {
	for _, running := range r.runningNow() {
		run, err := r.requireRun(ctx, running.id)
		if err != nil {
			return err
		}
		if run.value.ProjectID == projectID {
			running.work.abort(&Stop{Since: StopSince(run.value, r.nowMS())})
		}
	}
	return nil
}
