package deliveryhandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/baseline"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Shows is what a read shows of a write; see LastRead and Below.
type Shows string

// What a read shows.
const (
	ShowsEffect       Shows = "effect"
	ShowsNothing      Shows = "nothing"
	ShowsRewritten    Shows = "rewritten"
	ShowsUnidentified Shows = "unidentified"
	ShowsCommit       Shows = "commit"
	ShowsNone         Shows = "none"
	ShowsUnreached    Shows = "unreached"
	ShowsUnreadable   Shows = "unreadable"
)

// LastReadResult is what the read right before a settlement shows of a write; see Delivery.LastRead. With
// rewritten, Remote is the pull request a person rewrote; with unidentified, the pull request of Milo's that
// the write is settled on, whose tree shows in a commit no read can single out as the write's own. nothing
// carries in Replaced Milo's own pull request as the provider shows it when a person's pull request replaced
// it on the branch, so the settlement records that one closed.
type LastReadResult struct {
	Shows    Shows
	Remote   *cstore.RemotePull
	Replaced *cstore.RemotePull
}

// SettleRun reads a change run's earlier publication back by its receipts alone, as the control pass does for
// each publication whose answer was lost: whoever reads, nothing is ever admitted or sent. A run without a
// publication that may have reached the provider, such as one an administrator settled as not applied after
// the pass listed it, answers outcome_unknown, and so does a read that cannot establish the outcome; a
// settlement that lands while the read is under way answers conflict. Either leaves the receipt and the run as
// they are, for an explicit publication by a member with current authority over the request. A read joins a
// publication of the run already in progress here; a publication never joins a read.
func (d *Delivery) SettleRun(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, d.ctx, "runs", id)
	if err != nil {
		return nil, err
	}
	if err := check(run.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	return d.join(ctx, d.reads, d.reads, id, func() (*Pull, error) {
		return d.PublishRunOnce(ctx, actor, projectID, id, true)
	})
}

// submissions are the run's publish receipts that may have reached the provider; only these make a repeated
// call read-only.
func (d *Delivery) submissions(ctx context.Context, projectID, runID string) ([]*Operation, error) {
	operations, err := deliveryrecords.List[cstore.Operation](ctx, d.ctx, "operations", &projectID)
	if err != nil {
		return nil, err
	}
	var receipts []*Operation
	for _, operation := range operations {
		if operation.Value.Kind == cstore.Publish && operation.Value.TargetID == runID && projectshandler.MayHaveApplied(operation.Value) {
			receipts = append(receipts, operation)
		}
	}
	return receipts, nil
}

// SettleWriteInput is an administrator's settlement of a write: the receipt revision they reviewed, why, and
// the outcome (not_applied when empty; rewritten or unidentified).
type SettleWriteInput struct {
	Revision float64
	Reason   string
	Outcome  cstore.WriteSettlementOutcome
}

// SettleWrite is an administrator's settlement, after checking the provider, of an admitted write that holds
// the writes of its logical change while reads cannot establish its outcome — a publication, integration or CI
// repair commit still sent or unknown. Only a current project administrator may settle it, at the receipt
// revision they reviewed, with a reason, and only once no invocation can still be sending it (not_ready). Right
// before, the provider is read once more (see LastRead): a read that fails refuses the settlement
// (provider_unavailable), and so does one that shows what the settlement denies (conflict); either changes
// nothing.
//
// not_applied (the default) needs a read that shows nothing of the write, made once the write was last recorded
// ports.StoppedAdmissionMS ago (not_ready before): a request whose answer was lost may still land after an
// earlier read. The receipt becomes failed with who, when and why, so the logical change's next write is
// admitted again after a fresh authority check, and a publication's run waits visibly to be delivered again.
// When a person's pull request replaced Milo's on the branch, Milo's own is recorded as the provider showed it,
// no longer open, so that next write gets a branch of its own. rewritten settles a publication that made its
// branch's first pull request, which a person then rewrote so that no commit of it holds the write's tree (see
// settlePublication). unidentified settles any of these writes whose tree the read shows in a commit no read can
// single out as the write's own, or whose commits the read cannot all reach because the provider lists them only
// in part (see settlePublication and settleCommitWrite). The audit records each.
//
// A merge Milo sent whose outcome is unclear (see SettleableMerge) is settled the same way, only as not
// applied: the read right before must show its pull request neither merged nor in the provider's merge queue,
// and once settled, a merge of its head is admitted again after the merge's own checks.
func (d *Delivery) SettleWrite(ctx context.Context, actor *cstore.User, projectID, id string, input SettleWriteInput) (*Operation, error) {
	c := d.ctx
	outcome := input.Outcome
	if outcome == "" {
		outcome = cstore.NotApplied
	}
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	receipt, err := deliveryrecords.Require[cstore.Operation](ctx, c, "operations", id)
	if err != nil {
		return nil, err
	}
	if err := check(receipt.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	merge := SettleableMerge(receipt.Value)
	if err := check(MaySettle(receipt.Value), domain.NotReady); err != nil {
		return nil, err
	}
	if err := check(receipt.Value.Revision == input.Revision, domain.Conflict); err != nil {
		return nil, err
	}
	if err := check(outcome != cstore.Rewritten || receipt.Value.Kind == cstore.Publish, domain.InvalidInput); err != nil {
		return nil, err
	}
	if err := check(!merge || outcome == cstore.NotApplied, domain.InvalidInput); err != nil {
		return nil, err
	}
	recent := float64(d.now())-receipt.Value.UpdatedAt < ports.StoppedAdmissionMS
	sending := recent && receipt.Value.State == cstore.OperationStateSent && receipt.Value.TransmissionStarted
	if err := check(!(receipt.Value.Kind == cstore.Publish && d.Publishing(receipt.Value.TargetID)) && !sending, domain.NotReady); err != nil {
		return nil, err
	}
	read, err := d.LastRead(ctx, receipt.Value)
	if err != nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	want := Shows(outcome)
	if outcome == cstore.NotApplied {
		want = ShowsNothing
	}
	if err := check(read.Shows == want, domain.Conflict); err != nil {
		return nil, err
	}
	// The read shows nothing yet, but the request of an unknown write may still land.
	mayLand := recent && receipt.Value.State == cstore.OperationStateUnknown
	if err := check(outcome != cstore.NotApplied || !mayLand, domain.NotReady); err != nil {
		return nil, err
	}
	reason, err := c.Store.Redact(ctx, projectID, input.Reason)
	if err != nil {
		return nil, err
	}
	settlement := jsjson.Obj("actorId", actor.ID, "at", d.now(), "reason", reason, "outcome", string(outcome))
	if read.Shows == ShowsRewritten || read.Shows == ShowsUnidentified {
		if receipt.Value.Kind == cstore.Publish {
			return d.settlePublication(ctx, actor, receipt.Value, input.Revision, settlement, read.Remote)
		}
		return d.settleCommitWrite(ctx, actor, receipt.Value, input.Revision, settlement, read.Remote)
	}
	var replaced *cstore.RemotePull
	if read.Shows == ShowsNothing {
		replaced = read.Replaced
	}
	var merged *Pull
	var settled *Operation
	err = c.Write(ctx, actor.ID, projectID, "external.settled_not_applied", id, func(ctx context.Context) error {
		merged = nil
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Operation](ctx, c, "operations", id)
		if err != nil {
			return err
		}
		if err := check(current.Value.Revision == input.Revision && MaySettle(current.Value), domain.Conflict); err != nil {
			return err
		}
		if settled, err = deliveryrecords.Put[cstore.Operation](ctx, c, "operations", current.Object.Clone().
			Set("state", string(cstore.OperationStateFailed)).Set("settlement", settlement).Set("updatedAt", d.now()),
			current.Value.Revision); err != nil {
			return err
		}
		// A person's pull request replaced Milo's on the branch: Milo's own is recorded as the provider showed
		// it, no longer open, so no later write of the logical change goes onto that branch and the person's.
		if replaced != nil {
			pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
			if err != nil {
				return err
			}
			for _, own := range pulls {
				if own.Value.Remote.RemoteID != replaced.RemoteID {
					continue
				}
				next := ObservedPull(own.Object, jsonObject(replaced))
				if !same(next, own.Object) {
					stored, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next.Set("updatedAt", d.now()), own.Value.Revision)
					if err != nil {
						return err
					}
					if stored.Value.Remote.State == cstore.RemotePullStateMerged && own.Value.Remote.State != cstore.RemotePullStateMerged {
						merged = stored
					}
				}
				break
			}
		}
		if current.Value.Kind != cstore.Publish {
			return nil
		}
		run, err := deliveryrecords.Get[cstore.RunsClass](ctx, c, "runs", current.Value.TargetID)
		if err != nil || run == nil {
			return err
		}
		// An improvement request's publication continues on the next control pass from its own record instead.
		if run.Value.Kind == cstore.RunKindChange && run.Value.Improvement == nil &&
			member(run.Object, "resultId") == nil && !run.Value.CancelRequested &&
			slices.Contains([]cstore.RunStatus{cstore.RunStatusCompleted, cstore.RunStatusFailed, cstore.AwaitingExternal}, run.Value.Status) {
			_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs", run.Object.Clone().
				Set("status", string(cstore.AwaitingExternal)).Set("stage", "publication_waiting").
				Set("reason", NotAppliedReason).Set("updatedAt", d.now()), run.Value.Revision)
		}
		return err
	})
	if err != nil {
		return nil, err
	}
	if merged != nil {
		d.merged(ctx, merged, true)
	}
	return settled, nil
}

// NotAppliedReason is what a run whose publication an administrator settled as not applied says while it
// waits to be delivered again.
const NotAppliedReason = "관리자가 PR 전달을 미반영으로 확정했습니다. 다시 전달할 수 있습니다."

// appliedReceipt is the receipt of a write an administrator settled as applied: confirmed with the pull request
// the last read showed and the settlement.
func appliedReceipt(current *Operation, remote *cstore.RemotePull, settlement *jsjson.Object, now int64) *jsjson.Object {
	return current.Object.Clone().Set("state", string(cstore.OperationStateConfirmed)).
		Set("result", string(jsjson.MustStringify(jsonObject(remote)))).Set("settlement", settlement).Set("updatedAt", now)
}

// settlePublication records a publication an administrator settled as applied — rewritten by a person, or with
// no commit of its own identified: its receipt is confirmed with the pull request the last read showed, and
// that pull request becomes the logical change's pull request with no Milo head — nothing Milo published,
// checked or proved is on it, and nothing of this write is added to the heads Milo published there before — and
// the run that published it, or the candidate baseline it initializes, links it. So Milo writes nothing to it
// while it is open, and the logical change's next input revision gets a new pull request once it ends; its diff
// gets a review tier, review request and approvals anew. Refused (conflict) while the logical change has another
// open pull request, or when Milo records this one already and a person rewrote it, and (not_ready) for an
// improvement request: such a publication ends with the request instead (see EndsWithBatch).
func (d *Delivery) settlePublication(ctx context.Context, actor *cstore.User, receipt *cstore.Operation, revision float64,
	settlement *jsjson.Object, remote *cstore.RemotePull) (*Operation, error) {
	c := d.ctx
	projectID := receipt.ProjectID
	outcome, _ := settlement.String("outcome")
	applied := AppliedUnidentified
	if outcome == string(cstore.Rewritten) {
		applied = AppliedRewritten
	}
	var recorded *Pull
	recordedMerge := false
	var ended []*Run
	var settled *Operation
	err := c.Write(ctx, actor.ID, projectID, applied.Action, receipt.ID, func(ctx context.Context) error {
		ended = nil
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Operation](ctx, c, "operations", receipt.ID)
		if err != nil {
			return err
		}
		intent, intended := current.Value.Intent.Get()
		if err := check(current.Value.Revision == revision && Settleable(current.Value) && intended, domain.Conflict); err != nil {
			return err
		}
		logicalKey := intent.LogicalKey
		run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", current.Value.TargetID)
		if err != nil {
			return err
		}
		// An improvement request's publication, rewritten or with no commit identified, ends with the request.
		if err := check((run.Value.Kind == cstore.RunKindChange && run.Value.Improvement == nil) || run.Value.Kind == cstore.RunKindBaseline, domain.NotReady); err != nil {
			return err
		}
		pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
		if err != nil {
			return err
		}
		var earlier *Pull
		for _, pull := range pulls {
			if pull.Value.Remote.RemoteID == remote.RemoteID {
				earlier = pull
				break
			}
		}
		other := slices.ContainsFunc(pulls, func(pull *Pull) bool {
			return pull.Value.LogicalKey == logicalKey && pull.Value.Remote.State == cstore.Open && pull.Value.Remote.RemoteID != remote.RemoteID
		})
		if err := check((earlier == nil || (outcome == string(cstore.Unidentified) && earlier.Value.LogicalKey == logicalKey)) && !other, domain.Conflict); err != nil {
			return err
		}
		recordedMerge = remote.State == cstore.RemotePullStateMerged && (earlier == nil || earlier.Value.Remote.State != cstore.RemotePullStateMerged)
		var next *jsjson.Object
		heads := []any{}
		var expected float64
		if earlier != nil {
			next, expected, heads = earlier.Object.Clone(), earlier.Value.Revision, deliveryrecords.StringValues(RecordedHeads(earlier.Value))
		} else {
			entity, err := c.Entity(projectID, "")
			if err != nil {
				return err
			}
			next = entity.Object()
		}
		mergeState := cstore.NotRequested
		if remote.State == cstore.RemotePullStateMerged {
			mergeState = cstore.PullMergeStateMerged
		}
		next.Set("runId", run.Value.ID).Set("logicalKey", logicalKey).Set("remote", jsonObject(remote)).
			Set("testedHeadSha", nil).Set("publishedHeadSha", nil).Set("publishedHeads", heads).
			Set("developmentPassed", false).Set("provedHeadSha", nil).Set("reviewRequest", nil).Set("approvals", nil).
			Set("tierJudgment", nil).Set("tierBasis", nil).
			Set("tierFloor", orNullMember(objectOf(earlier), "tierFloor")).
			Set("tierLabel", orNullMember(objectOf(earlier), "tierLabel")).
			Set("tierComment", orNullMember(objectOf(earlier), "tierComment")).
			Set("mergeState", string(mergeState)).Set("mergeReasons", []any{}).Set("updatedAt", d.now())
		if recorded, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, expected); err != nil {
			return err
		}
		latest, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
		if err != nil {
			return err
		}
		draft := remote.Draft
		if latest.Value.PublicationDraft != nil {
			draft = *latest.Value.PublicationDraft
		}
		reason := applied.Reason
		if err := d.recordDelivered(ctx, latest, recorded.Value.ID, draft, &ended, &reason); err != nil {
			return err
		}
		if run.Value.Kind == cstore.RunKindBaseline && run.Value.ResultID != nil && *run.Value.ResultID != "" {
			candidate, err := deliveryrecords.Get[cstore.Baseline](ctx, c, "baselines", *run.Value.ResultID)
			if err != nil {
				return err
			}
			if candidate != nil && candidate.Value.Status == cstore.BaselineStatusCandidate {
				if _, err := deliveryrecords.Put[cstore.Baseline](ctx, c, "baselines", candidate.Object.Clone().
					Set("pullId", recorded.Value.ID).Set("status", string(cstore.AwaitingMerge)).Set("updatedAt", d.now()),
					candidate.Value.Revision); err != nil {
					return err
				}
			}
		}
		settled, err = deliveryrecords.Put[cstore.Operation](ctx, c, "operations", appliedReceipt(current, remote, settlement, d.now()), current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	d.observeEnds(ended)
	d.afterSettled(ctx, actor, recorded, recordedMerge)
	return settled, nil
}

func objectOf(record *Pull) *jsjson.Object {
	if record == nil {
		return nil
	}
	return record.Object
}

// settleCommitWrite records an integration or CI repair commit an administrator settled as applied with no
// commit of its own identified: its receipt is confirmed with the pull request the last read showed, and the
// pull request gets no Milo head for it. The heads Milo published there before stay Milo's, but none is its
// current head any more, so Milo writes nothing more to it while it is open and the logical change's next input
// revision gets a new pull request once it ends. An integration's target counts as integrated; the head's tier,
// review request, approvals, landing and CI repair are established anew, and nothing reads the commit back
// again. Refused (conflict) when the pull request the read showed is not the one the commit was made on.
func (d *Delivery) settleCommitWrite(ctx context.Context, actor *cstore.User, receipt *cstore.Operation, revision float64,
	settlement *jsjson.Object, remote *cstore.RemotePull) (*Operation, error) {
	c := d.ctx
	projectID := receipt.ProjectID
	var recorded *Pull
	recordedMerge := false
	var settled *Operation
	err := c.Write(ctx, actor.ID, projectID, AppliedUnidentified.Action, receipt.ID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Operation](ctx, c, "operations", receipt.ID)
		if err != nil {
			return err
		}
		intent, intended := current.Value.Intent.Get()
		if err := check(current.Value.Revision == revision && Settleable(current.Value) && intended, domain.Conflict); err != nil {
			return err
		}
		pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", current.Value.TargetID)
		if err != nil {
			return err
		}
		if err := check(pull.Value.Remote.RemoteID == remote.RemoteID, domain.Conflict); err != nil {
			return err
		}
		recordedMerge = remote.State == cstore.RemotePullStateMerged && pull.Value.Remote.State != cstore.RemotePullStateMerged
		mergeState := cstore.NotRequested
		if remote.State == cstore.RemotePullStateMerged {
			mergeState = cstore.PullMergeStateMerged
		}
		next := pull.Object.Clone().Set("remote", jsonObject(remote)).Set("publishedHeadSha", nil).
			Set("publishedHeads", deliveryrecords.StringValues(RecordedHeads(pull.Value)))
		if current.Value.Kind == cstore.Integrate {
			next.Set("integratedBase", intent.Base)
		}
		next.Set("developmentPassed", false).Set("tierJudgment", nil).Set("tierBasis", nil).Set("reviewRequest", nil).
			Set("approvals", nil).Set("landing", nil).Set("ciRepair", nil).Set("mergeState", string(mergeState)).
			Set("mergeReasons", []any{}).Set("updatedAt", d.now())
		if recorded, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, pull.Value.Revision); err != nil {
			return err
		}
		settled, err = deliveryrecords.Put[cstore.Operation](ctx, c, "operations", appliedReceipt(current, remote, settlement, d.now()), current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	d.afterSettled(ctx, actor, recorded, recordedMerge)
	return settled, nil
}

// afterSettled is what follows recording a write an administrator settled as applied: a merge the record shows
// for the first time is followed up, and the tier label of an earlier diff is removed from the pull request.
func (d *Delivery) afterSettled(ctx context.Context, actor *cstore.User, recorded *Pull, merged bool) {
	if recorded == nil {
		return
	}
	if merged {
		d.merged(ctx, recorded, true)
	}
	d.releaseTierLabel(ctx, actor, recorded)
}

// holds reports, for a commit sha, whether its tree is exactly source with changes applied.
type holds func(ctx context.Context, sha string) (bool, error)

func (d *Delivery) holdsTree(project *cstore.Project, credential sourceport.Credential, source *runtime.RuntimeSnapshot, changes []cstore.FileChange) holds {
	return func(ctx context.Context, sha string) (bool, error) {
		tree, err := d.ctx.Source.Snapshot(ctx, project.Connection, credential, sha)
		if err != nil {
			return false, err
		}
		return baseline.TreeIsSourcePlusChanges(*source, changes, *tree), nil
	}
}

// LastRead is what reading the provider once more right before a settlement shows of an admitted write, judged
// by the exact tree it intended (its base with its changes) on the commits that can be its own (see Below) and
// only against the pull request it was made on (see OwnPull):
//
//   - effect when the write may have applied or reads could still establish it: its branch moved past what its
//     pull request shows, a publication pushed its branch without a pull request, the branch shows a pull
//     request Milo recorded for another write in place of Milo's own one, its head or the single commit that can
//     be its own holds the tree on Milo's own pull request (the read-back records it), or the pull request moved
//     while its commits were read.
//   - nothing when none of it shows, a person's commit on a recorded pull request included.
//   - rewritten for a publication that made its branch's first pull request, none of whose commits that can be
//     its own holds the tree, as after a person's rebase or force-push.
//   - unidentified when the tree shows in a commit no read can single out as the write's own — another commit
//     that can be its own holds it too — or when the provider's listing limit keeps the read from every commit
//     that can be its own.
//
// While Milo's own pull request is open, the write is judged on it, whatever other pull requests a person
// opened from its branch. When the branch shows a person's pull request in place of Milo's own one that the
// write was made on and that is no longer open, the person's pull request is read only for the write's tree:
// what would be effect because the tree shows is unidentified there, and the write is settled on Milo's own
// pull request as the provider shows it now; nothing is recorded on the person's. A publication that made its
// branch's first pull request, when no single pull request on the branch was opened by the connection's own
// identity, is judged by its branch alone, as a push whose pull request write was lost: nothing once the branch
// is gone, effect while it shows. A read that fails fails, and a pull request that moves while it is read shows
// effect, so either settlement is refused.
func (d *Delivery) LastRead(ctx context.Context, receipt *cstore.Operation) (LastReadResult, error) {
	c := d.ctx
	effect := LastReadResult{Shows: ShowsEffect}
	if receipt.Kind == cstore.Merge {
		return d.lastMergeRead(ctx, receipt)
	}
	intent, _ := receipt.Intent.Get()
	stored, err := deliveryrecords.Require[cstore.Project](ctx, c, "projects", receipt.ProjectID)
	if err != nil {
		return LastReadResult{}, err
	}
	project := stored.Value
	credential, err := d.credential(ctx, project)
	if err != nil {
		return LastReadResult{}, err
	}
	// Both are read, as one read of the branch; either failing fails the read.
	shown, err := c.Source.FindPull(ctx, target(project), credential, intent.Branch)
	branchHead, branchErr := c.Source.ReadBranch(ctx, project.Connection, credential, intent.Branch)
	if err != nil {
		return LastReadResult{}, err
	}
	if branchErr != nil {
		return LastReadResult{}, branchErr
	}
	if shown == nil {
		if branchHead == nil {
			return LastReadResult{Shows: ShowsNothing}, nil
		}
		return effect, nil
	}
	pull, err := d.OwnPull(ctx, project, credential, writeOf(receipt), shown)
	if err != nil {
		return LastReadResult{}, err
	}
	remote := pull.Remote
	if branchHead != nil && *branchHead != remote.HeadSHA || branchHead == nil && remote.State == cstore.Open {
		return effect, nil
	}
	// The pull request of Milo's the write is settled on, and Milo's own one when another replaced it.
	settledOn := remote
	var replaced *cstore.RemotePull
	if !pull.Mine {
		pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &project.ID)
		if err != nil {
			return LastReadResult{}, err
		}
		recorded := slices.ContainsFunc(pulls, func(item *Pull) bool { return item.Value.Remote.RemoteID == remote.RemoteID })
		// A publication none of whose branch's pull requests can be its own made none Milo can tell: its branch
		// alone shows what it did, as for a push whose pull request write was lost.
		if pull.OwnID == nil && !recorded && receipt.Kind == cstore.Publish {
			if branchHead == nil {
				return LastReadResult{Shows: ShowsNothing}, nil
			}
			return effect, nil
		}
		if pull.Closed == nil || recorded {
			return effect, nil
		}
		settledOn, replaced = pull.Closed, pull.Closed
	}
	// What a read-back records by itself on Milo's own pull request; on a person's no read singles it out.
	established := effect
	if !pull.Mine {
		established = LastReadResult{Shows: ShowsUnidentified, Remote: settledOn}
	}
	nothing := LastReadResult{Shows: ShowsNothing, Replaced: replaced}
	var heads []string
	if pull.Own != nil {
		heads = RecordedHeads(pull.Own.Value)
	}
	source, err := c.Source.Snapshot(ctx, project.Connection, credential, intent.Base)
	if err != nil {
		return LastReadResult{}, err
	}
	holds := d.holdsTree(project, credential, source, intent.Changes)
	// An integration or CI repair commit onto an unmoved head that already holds its tree is read back as having
	// changed nothing only while the pull request is up to date, as its read-back does.
	if receipt.Kind != cstore.Publish && intent.Head != nil && remote.HeadSHA == *intent.Head {
		if upToDate, known := remote.UpToDate.Get(); known && !upToDate {
			return nothing, nil
		}
		held, err := holds(ctx, remote.HeadSHA)
		if err != nil {
			return LastReadResult{}, err
		}
		if held {
			return established, nil
		}
		return nothing, nil
	}
	held, err := holds(ctx, remote.HeadSHA)
	if err != nil {
		return LastReadResult{}, err
	}
	if held {
		return established, nil
	}
	if slices.Contains(heads, remote.HeadSHA) {
		return nothing, nil
	}
	below := append([]string{}, heads...)
	if intent.Head != nil && *intent.Head != "" {
		below = append(below, *intent.Head)
	}
	below = deliveryrecords.Unique(append(below, intent.Base))
	beneath, err := d.Below(ctx, project, credential, remote, below, intent.Head, intent.Base, holds)
	if err != nil {
		return LastReadResult{}, err
	}
	switch beneath.Shows {
	case ShowsUnidentified, ShowsUnreached:
		return LastReadResult{Shows: ShowsUnidentified, Remote: settledOn}, nil
	case ShowsCommit:
		return established, nil
	case ShowsUnreadable:
		return effect, nil
	}
	if pull.Own != nil || replaced != nil {
		return nothing, nil
	}
	if receipt.Kind == cstore.Publish {
		return LastReadResult{Shows: ShowsRewritten, Remote: remote}, nil
	}
	return effect, nil
}

// lastMergeRead is what the read right before a settlement shows of a merge: its pull request merged, or in the
// provider's merge queue, shows its effect; open or closed without either shows nothing. A read that fails fails.
func (d *Delivery) lastMergeRead(ctx context.Context, receipt *cstore.Operation) (LastReadResult, error) {
	c := d.ctx
	pull, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", receipt.TargetID)
	if err != nil {
		return LastReadResult{}, err
	}
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", receipt.ProjectID)
	if err != nil {
		return LastReadResult{}, err
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return LastReadResult{}, err
	}
	remote, err := c.Source.Pull(ctx, target(project), credential, pull.Remote.RemoteID)
	if err != nil {
		return LastReadResult{}, err
	}
	if remote.State == cstore.RemotePullStateMerged || remote.MergeQueued {
		return LastReadResult{Shows: ShowsEffect}, nil
	}
	return LastReadResult{Shows: ShowsNothing}, nil
}

// SettleImprovement reads back the commit of the improvement request runID whose answer was lost by its receipt
// alone, whatever its pull request shows now, open, closed or merged, and in a project that is active or not:
// nothing is admitted or sent. Only a receipt no invocation can still be sending is read (see StoppedWrite).
// Once the read confirms the commit, the request counts it as published, as PublishImprovement does. Answers
// the pull request the read settled the commit on, or nil, reading nothing, while the request has no such
// receipt. A read that cannot establish the outcome fails (outcome_unknown) and leaves the receipt as it was,
// for the next read or an administrator.
func (d *Delivery) SettleImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) (*Pull, error) {
	if _, err := d.ctx.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, d.ctx, "runs", runID)
	if err != nil {
		return nil, err
	}
	if err := check(run.Value.ProjectID == projectID && factoryloopdomain.IsImprovementRun(run.Value), domain.NotFound); err != nil {
		return nil, err
	}
	now := float64(d.now())
	receipts, err := d.submissions(ctx, projectID, runID)
	if err != nil {
		return nil, err
	}
	stopped := slices.ContainsFunc(receipts, func(receipt *Operation) bool { return StoppedWrite(receipt.Value, now) })
	improvement := run.Value.Improvement
	if !stopped || (improvement.Published != nil && *improvement.Published) || improvement.Commit == nil {
		return nil, nil
	}
	return d.publishCommit(ctx, actor, run, true)
}

// SettleBaseline settles the initialization publication of a candidate baseline from its receipt by reading
// the provider only, then links the PR it finds. Nothing is ever sent: a candidate without a matching receipt,
// or one the provider cannot show yet, answers outcome_unknown and stays as it was.
func (d *Delivery) SettleBaseline(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	candidate, err := deliveryrecords.Require[cstore.Baseline](ctx, d.ctx, "baselines", id)
	if err != nil {
		return nil, err
	}
	if err := check(candidate.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	return d.initialization(ctx, actor, projectID, id, candidate.Value.Revision, true)
}

// assertSettled holds a new write of a logical change while another write of it may have reached the provider
// without a confirmed outcome: a publication of any of its runs, or an integration or CI repair commit on its
// pull request. Only reading that write back settles it, so the new one is refused with outcome_unknown; own
// names the receipt being admitted, which never blocks itself.
func (d *Delivery) assertSettled(ctx context.Context, projectID, logicalKey string, kind cstore.OperationKind, key string) error {
	c := d.ctx
	runs, err := deliveryrecords.List[cstore.RunsClass](ctx, c, "runs", &projectID)
	if err != nil {
		return err
	}
	ofRuns := map[string]bool{}
	for _, run := range runs {
		if run.Value.LogicalKey == logicalKey {
			ofRuns[run.Value.ID] = true
		}
	}
	pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
	if err != nil {
		return err
	}
	ofPulls := map[string]bool{}
	for _, pull := range pulls {
		if pull.Value.LogicalKey == logicalKey {
			ofPulls[pull.Value.ID] = true
		}
	}
	operations, err := deliveryrecords.List[cstore.Operation](ctx, c, "operations", &projectID)
	if err != nil {
		return err
	}
	for _, item := range operations {
		operation := item.Value
		unclear := operation.State == cstore.OperationStateSent || operation.State == cstore.OperationStateUnknown
		own := operation.Kind == kind && operation.Key == key
		ofChange := (operation.Kind == cstore.Publish && ofRuns[operation.TargetID]) ||
			((operation.Kind == cstore.Integrate || operation.Kind == cstore.CiRepair) && ofPulls[operation.TargetID])
		if unclear && !own && ofChange {
			return fail(domain.OutcomeUnknown)
		}
	}
	return nil
}

// recordedResult is the pull request that already records the confirmed outcome of receipt as run's result: the
// run links it and Milo recorded the head the receipt confirmed on it, or an administrator settled the receipt
// as applied — rewritten by a person, or with no commit of its own identified. Nil while that outcome is not
// recorded yet.
func (d *Delivery) recordedResult(ctx context.Context, run *Run, receipt *Operation) (*Pull, error) {
	if receipt == nil || receipt.Value.State != cstore.OperationStateConfirmed || receipt.Value.Result == nil ||
		*receipt.Value.Result == "" || run.Value.ResultID == nil || *run.Value.ResultID == "" {
		return nil, nil
	}
	result, err := jsjson.Parse(*receipt.Value.Result)
	if err != nil {
		return nil, err
	}
	pull, err := deliveryrecords.Get[cstore.PullsClass](ctx, d.ctx, "pulls", *run.Value.ResultID)
	if err != nil || pull == nil {
		return nil, err
	}
	settlement, _ := receipt.Value.Settlement.Get()
	appliedSettlement := settlement.Outcome == cstore.Rewritten || settlement.Outcome == cstore.Unidentified
	heads := deliveryrecords.StringValues(pull.Value.PublishedHeads)
	heads = append(heads, nullText(pull.Value.PublishedHeadSHA))
	head := deliveryrecords.Member(result, "headSha")
	if deliveryrecords.Nullish(head) {
		head = nil
	}
	if js.StrictEqual(pull.Value.Remote.RemoteID, deliveryrecords.Member(result, "remoteId")) &&
		(appliedSettlement || slices.ContainsFunc(heads, func(item any) bool { return js.StrictEqual(item, head) })) {
		return pull, nil
	}
	return nil, nil
}

// settledOnUnchanged records a lost publication that a read-back settled on a head an earlier write produced
// and that already holds exactly the tree this write intended. Nothing new reached the code, so the pull request
// keeps its run, its proved and checked head, its review tier, approvals and labels: the run only learns where
// its changes are delivered. The pull request is then read again like any refresh.
func (d *Delivery) settledOnUnchanged(ctx context.Context, actor *cstore.User, projectID string, run *Run, logicalKey string,
	remote *cstore.RemotePull, draft bool) (*Pull, error) {
	c := d.ctx
	var ended []*Run
	var pull *Pull
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		ended = nil
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
			return err
		}
		all, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
		if err != nil {
			return err
		}
		var pulls []*Pull
		for _, item := range all {
			if item.Value.LogicalKey == logicalKey {
				pulls = append(pulls, item)
			}
		}
		pull = nil
		for _, item := range pulls {
			if item.Value.Remote.RemoteID == remote.RemoteID {
				pull = item
				break
			}
		}
		if err := check(pull != nil, domain.OutcomeUnknown); err != nil {
			return err
		}
		if err := check(!slices.ContainsFunc(pulls, func(item *Pull) bool {
			return item.Value.Remote.State == cstore.Open && item.Value.Remote.RemoteID != remote.RemoteID
		}), domain.Conflict); err != nil {
			return err
		}
		latest, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
		if err != nil {
			return err
		}
		if err := d.recordDelivered(ctx, latest, pull.Value.ID, draft, &ended, nil); err != nil {
			return err
		}
		return c.Store.Audit(ctx, projectID, actor.ID, "publication.recorded", pull.Value.ID, d.now())
	})
	if err != nil {
		return nil, err
	}
	d.observeEnds(ended)
	// The record is made; a refresh the provider cannot answer now is repeated by the next poll.
	refreshed, err := d.Refresh(ctx, actor, projectID, pull.Value.ID)
	if err != nil {
		return pull, nil
	}
	return refreshed, nil
}
