package deliveryhandler

import (
	"context"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Write is what the rules that read a write back need of it: its kind, its target (the run of a publication,
// the pull request of an integration or CI repair commit) and what it intended, nil for nothing recorded.
type Write struct {
	Kind     cstore.OperationKind
	TargetID string
	Intent   *cstore.WriteIntent
}

func writeOf(operation *cstore.Operation) Write {
	write := Write{Kind: operation.Kind, TargetID: operation.TargetID}
	if intent, ok := operation.Intent.Get(); ok {
		write.Intent = &intent
	}
	return write
}

// OwnPull is the pull request a write is judged on; see Delivery.OwnPull.
type OwnPull struct {
	// Own is Milo's record of its own pull request; nil while it has none.
	Own *Pull
	// OwnID is that pull request's provider id; nil when none is known.
	OwnID *string
	// Remote is the pull request to judge the write on: Milo's own while it is open, the shown one otherwise.
	Remote *cstore.RemotePull
	// Mine reports whether Remote is Milo's own.
	Mine bool
	// Closed is Milo's own as the provider shows it now when it is no longer open and the shown one is another.
	Closed *cstore.RemotePull
}

// OwnPull applies the one rule every read-back and settlement of a lost write follows: only the pull request
// Milo made the write on counts, by its provider id, never another one its branch shows. That is an integration
// or CI repair commit's own recorded pull request, and for a publication the logical change's recorded pull
// request on the write's branch, which an update was made on: a new pull request never goes onto a branch an
// earlier one of the logical change is on, so a branch carries at most one of Milo's. A publication that makes
// its branch's first pull request has none recorded: its own is the single pull request on that branch the
// connection's own identity opened, as the provider lists them, and none when no such pull request or several
// exist, so nothing is read back for it.
//
// shown is the pull request the provider answers the branch with. When it is not Milo's own, Milo's own is read
// by its id: a person may open their own pull request from Milo's branch, into another base while Milo's stays
// open, and a provider may list theirs first, also once it is closed. While Milo's own is open on the branch it
// is the pull request the write is judged on, so another one the branch shows never hides the write. A read
// that fails fails.
func (d *Delivery) OwnPull(ctx context.Context, project *cstore.Project, credential sourceport.Credential, write Write, shown *cstore.RemotePull) (OwnPull, error) {
	c := d.ctx
	var own *Pull
	if write.Kind == cstore.Publish {
		pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &project.ID)
		if err != nil {
			return OwnPull{}, err
		}
		for _, pull := range pulls {
			if write.Intent != nil && pull.Value.LogicalKey == write.Intent.LogicalKey && pull.Value.Remote.Branch == write.Intent.Branch {
				own = pull
				break
			}
		}
	} else {
		var err error
		if own, err = deliveryrecords.Get[cstore.PullsClass](ctx, c, "pulls", write.TargetID); err != nil {
			return OwnPull{}, err
		}
	}
	var ownID *string
	if own != nil {
		ownID = &own.Value.Remote.RemoteID
	}
	if own == nil && write.Kind == cstore.Publish && write.Intent != nil {
		listed, err := c.Source.BranchPulls(ctx, project.Connection, credential, write.Intent.Branch)
		if err != nil {
			return OwnPull{}, err
		}
		var made []sourceport.BranchPull
		for _, pull := range listed {
			if pull.Milo {
				made = append(made, pull)
			}
		}
		if len(made) == 1 {
			ownID = &made[0].RemoteID
		}
	}
	answer := OwnPull{Own: own, OwnID: ownID, Remote: shown}
	if ownID == nil {
		return answer, nil
	}
	if shown.RemoteID == *ownID {
		answer.Mine = true
		return answer, nil
	}
	current, err := c.Source.Pull(ctx, target(project), credential, *ownID)
	if err != nil {
		return OwnPull{}, err
	}
	if current.RemoteID != *ownID || current.Branch != shown.Branch {
		return answer, nil
	}
	if current.State == cstore.Open {
		answer.Remote, answer.Mine = current, true
	} else {
		answer.Closed = current
	}
	return answer, nil
}

// EndsWithBatch reports whether an improvement batch may end together with its publication receipt, whose
// outcome reads could not establish: no invocation can still be sending it, and the read right before the end
// (see LastRead) shows either that a person rewrote the pull request it made (rewritten), or that the
// publication's tree shows — on its pull request, or on a person's that replaced Milo's closed one on its
// branch — in a commit no read can single out, or that the provider's listing limit keeps the read from its
// commit (unidentified). Neither can be matched to the batch's improvement points, so the publication ends with
// the batch instead of being settled. A read that fails fails, so the end is refused and nothing changes.
func (d *Delivery) EndsWithBatch(ctx context.Context, receipt *cstore.Operation) (bool, error) {
	if _, ok := receipt.Intent.Get(); receipt.Kind != cstore.Publish || !ok || d.Publishing(receipt.TargetID) {
		return false, nil
	}
	if !StoppedWrite(receipt, float64(d.now())) {
		return false, nil
	}
	read, err := d.LastRead(ctx, receipt)
	if err != nil {
		return false, err
	}
	return read.Shows == ShowsRewritten || read.Shows == ShowsUnidentified, nil
}

// awaitEndedPulls holds a new write of run while a pull request of an improvement batch that ended stays open:
// the pull request of a publication of the same logical change that ended with its batch (rewritten), which
// stays the person's, or Milo's own Draft PR of a batch that ended (endedPulls), which no later run writes to.
// So the logical change never gets a second open improvement pull request beside it. The run then shows why it
// waits, and the write is refused with not_ready; once the provider shows each of them closed or merged (a
// recorded one is refreshed so), the write goes on, on a branch of its own, and the reason is cleared.
func (d *Delivery) awaitEndedPulls(ctx context.Context, actor *cstore.User, project *cstore.Project, credential sourceport.Credential,
	run *Run, rewritten []*Operation, endedPulls []*Pull) error {
	c := d.ctx
	waiting := ""
	for _, pull := range endedPulls {
		current, err := d.Refresh(ctx, actor, project.ID, pull.Value.ID)
		if err != nil {
			return err
		}
		if current.Value.Remote.State == cstore.Open {
			waiting = EndedPullOpen + ": " + current.Value.Remote.URL
			break
		}
	}
	if waiting == "" {
		var branches []string
		for _, receipt := range rewritten {
			intent, _ := receipt.Value.Intent.Get()
			branches = append(branches, intent.Branch)
		}
		for _, branch := range deliveryrecords.Unique(branches) {
			remote, err := c.Source.FindPull(ctx, target(project), credential, branch)
			if err != nil {
				return err
			}
			if remote != nil && remote.State == cstore.Open {
				waiting = PersonsPullOpen + ": " + remote.URL
				break
			}
		}
	}
	var reason any
	if waiting != "" {
		reason = waiting + ". 그 PR이 닫히거나 병합되면 게시합니다."
	}
	current, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
	if err != nil {
		return err
	}
	var shown any
	if current.Value.Reason != nil && slices.ContainsFunc(Waits, func(prefix string) bool { return strings.HasPrefix(*current.Value.Reason, prefix) }) {
		shown = *current.Value.Reason
	}
	if shown != reason {
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
			if err != nil {
				return err
			}
			_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs",
				latest.Object.Clone().Set("reason", reason).Set("updatedAt", d.now()), latest.Value.Revision)
			return err
		})
		if err != nil {
			return err
		}
	}
	return check(waiting == "", domain.NotReady)
}

// endedBatchPulls are the open pull requests of the logical change (history) that belong to an improvement
// batch that ended (an administrator or Milo ended it, or its bundle was rejected), other than the one run
// continues as the redo of its own batch. Milo writes to none of them again; a new write waits while one is
// open. Only an improvement batch's write has any.
func (d *Delivery) endedBatchPulls(ctx context.Context, projectID string, history []*Pull, run *Run) ([]*Pull, error) {
	if !factoryloopdomain.IsImprovementRun(run.Value) {
		return nil, nil
	}
	var open []*Pull
	for _, pull := range history {
		predecessor := run.Value.PredecessorID != nil && pull.Value.RunID == *run.Value.PredecessorID
		if pull.Value.Remote.State == cstore.Open && pull.Value.RunID != run.Value.ID && !predecessor {
			open = append(open, pull)
		}
	}
	if len(open) == 0 {
		return nil, nil
	}
	evolutions, err := deliveryrecords.List[cstore.Evolution](ctx, d.ctx, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	bundles := map[string]cstore.Evolution{}
	for _, evolution := range evolutions {
		bundles[evolution.Value.ID] = *evolution.Value
	}
	pulls := make([]cstore.PullsClass, len(history))
	for i, pull := range history {
		pulls[i] = *pull.Value
	}
	var ended []*Pull
	for _, pull := range open {
		owner, err := deliveryrecords.Get[cstore.RunsClass](ctx, d.ctx, "runs", pull.Value.RunID)
		if err != nil {
			return nil, err
		}
		if owner != nil && factoryloopdomain.IsImprovementRun(owner.Value) &&
			factoryloopdomain.StateOfBatch(owner.Value, pulls, bundles) == factoryloopdomain.BatchEnded {
			ended = append(ended, pull)
		}
	}
	return ended, nil
}

// recordDelivered records, in the caller's transaction, latest once its publication's remote result is
// recorded on the pull request resultID, with reason instead of the publication's own when given (non-nil); a
// template error the run ended on stays in front of either (see WithTemplateError). A run that had not ended
// yet, such as one waiting for its publication, ends with this write and joins ended, which the caller counts
// once its transaction committed (see observeEnds); a run whose step already ended it keeps the one end that
// step counted.
func (d *Delivery) recordDelivered(ctx context.Context, latest *Run, resultID string, draft bool, ended *[]*Run, reason *string) error {
	next := d.delivered(latest, resultID, draft)
	if reason != nil {
		next.Set("reason", nullText(WithTemplateError(latest.Value, reason)))
	}
	run, err := deliveryrecords.Put[cstore.RunsClass](ctx, d.ctx, "runs", next, latest.Value.Revision)
	if err != nil {
		return err
	}
	if !domain.RunEnded(latest.Value.Status) {
		*ended = append(*ended, run)
	}
	return nil
}

// delivered is the run once its publication's remote result is recorded on the pull request resultID: a
// baseline run keeps its baseline result, whose record links its initialization PR; a draft waits for manual
// review, and a run that ended on its work template keeps that error in front of it as its reason.
func (d *Delivery) delivered(run *Run, resultID string, draft bool) *jsjson.Object {
	next := run.Object.Clone()
	if run.Value.Kind != cstore.RunKindBaseline {
		next.Set("resultId", resultID)
	}
	status, stage := cstore.RunStatusCompleted, "published"
	if draft {
		stage = "draft_published"
	}
	if run.Value.CancelRequested {
		status, stage = cstore.RunStatusCancelled, "remote_result_confirmed"
	}
	var reason *string
	if draft {
		review := ManualReview
		if bootstrap(run.Value) {
			review = BootstrapReview
		}
		reason = &review
	}
	return next.Set("status", string(status)).Set("stage", stage).
		Set("reason", nullText(WithTemplateError(run.Value, reason))).Set("updatedAt", d.now())
}
