package deliveryhandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// FoundCommit is a Milo commit a read-back established on its pull request's branch: the pull request as the
// commit left it (Written, whose head is the commit), as the provider shows it now (Now, whose head may be a
// person's later commit), and whether the head did not move because it already held what the commit would
// carry.
type FoundCommit struct {
	Written   *cstore.RemotePull
	Now       *cstore.RemotePull
	Unchanged bool
}

// RepairInput is a CI repair round's changes and the round that made them (nil for none).
type RepairInput struct {
	Changes []cstore.FileChange
	Round   *cstore.RunsClass
}

// IntegrateInput is a commit Milo adds onto an open pull request: the target commit it is published on, its
// changes, whether it is a CI repair round's, and the round that made it (nil for none).
type IntegrateInput struct {
	TargetSHA string
	Changes   []cstore.FileChange
	Repair    bool
	Round     *cstore.RunsClass
}

// Repair publishes a CI repair round's changes as one new commit on the verified head. Publication is expressed
// against the current target tip, so the changes are the difference from the tip to the head with the repair
// applied. The pull request contains the tip, so the commit's only parent is the head, and the integration base
// it records stays as it was.
func (d *Delivery) Repair(ctx context.Context, actor *cstore.User, projectID, pullID string, input RepairInput) (*Pull, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
	if err != nil {
		return nil, err
	}
	upToDate, known := pull.Value.Remote.UpToDate.Get()
	if err := check(pull.Value.ProjectID == projectID && (!known || upToDate), domain.Conflict); err != nil {
		return nil, err
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	source, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	tip := source.BranchSHA
	// Both trees are read; either failing fails the repair.
	head, err := c.Source.Snapshot(ctx, project.Connection, credential, pull.Value.Remote.HeadSHA)
	targetTree, targetErr := c.Source.Snapshot(ctx, project.Connection, credential, tip)
	if err != nil {
		return nil, err
	}
	if targetErr != nil {
		return nil, targetErr
	}
	if err := check(head.Complete && targetTree.Complete, domain.NotReady); err != nil {
		return nil, err
	}
	changes, err := RepairedFromTip(*targetTree, *head, input.Changes)
	if err != nil {
		return nil, err
	}
	return d.Integrate(ctx, actor, projectID, pullID, IntegrateInput{TargetSHA: tip, Changes: changes, Repair: true, Round: input.Round})
}

// Integrate integrates the target tip into an open Milo pull request: the pull request's changes are published
// again on the tip as a new commit whose parents are the current head and the tip, so the branch keeps every
// commit and nothing is force-pushed. Only a head Milo itself published is integrated; a person's later commit
// leaves integration to people. The new head is Milo's and needs checks, a review tier and approvals again.
// Like a merge, it is sent only while the request still stands behind the change (see PullWorkStops): not held,
// cancelled or replaced, and ready with the analysis the change was made under. A lost response is settled by
// reading the branch, never by writing again: the receipt keeps what it intended, so a later pass reads it back
// by itself (see SettleCommit). With Repair the commit is a CI repair round's and the integration base it
// records stays as it was. The committer's current role, the project's active state and the head are checked
// again right before anything is sent. The commit message names the round that made the commit or the
// integrated target, and the description sent with it ties the delivered run's evidence to the head it proved
// (see PublicationBody). Before a new commit is admitted, the pull request is read by its id: one a person
// closed meanwhile is recorded so and gets nothing (conflict), and the connector writes only while that pull
// request is open on the branch at the expected head, so nothing is ever recorded on or written to a person's
// pull request opened from the branch.
func (d *Delivery) Integrate(ctx context.Context, actor *cstore.User, projectID, pullID string, input IntegrateInput) (*Pull, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
	if err != nil {
		return nil, err
	}
	if err := check(pull.Value.ProjectID == projectID && pull.Value.Remote.State == cstore.Open, domain.NotFound); err != nil {
		return nil, err
	}
	published := pull.Value.PublishedHeadSHA
	if err := check(published != nil && *published == pull.Value.Remote.HeadSHA, domain.Conflict); err != nil {
		return nil, err
	}
	if err := check(len(input.Changes) > 0, domain.NotReady); err != nil {
		return nil, err
	}
	head := pull.Value.Remote.HeadSHA
	kind, key := cstore.Integrate, pull.Value.ID+":"+head+":"+input.TargetSHA
	if input.Repair {
		kind, key = cstore.CiRepair, "repair:"+key
	}
	// Before Milo pushes a new commit onto its pull request's branch, that pull request is read by its id: one a
	// person closed meanwhile is recorded so and its branch gets nothing, so a person's pull request opened from
	// that branch is never written to, and a head that moved is not integrated. A commit admitted earlier is only
	// read back.
	earlier, err := deliveryrecords.Get[cstore.Operation](ctx, c, "operations", projectshandler.ReceiptID(projectID, kind, key))
	if err != nil {
		return nil, err
	}
	if earlier == nil || !projectshandler.MayHaveApplied(earlier.Value) {
		if pull, err = d.Refresh(ctx, actor, projectID, pullID); err != nil {
			return nil, err
		}
		if err := check(pull.Value.Remote.State == cstore.Open && pull.Value.Remote.HeadSHA == head, domain.Conflict); err != nil {
			return nil, err
		}
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return nil, err
	}
	request, err := deliveryrecords.Require[cstore.WorkRequest](ctx, c, "requests", *run.Value.RequestID)
	if err != nil {
		return nil, err
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	later := LaterCommit{Kind: Integration, EvidenceHead: nullableText(pull.Value.ProvedHeadSHA), Round: input.Round}
	switch {
	case input.Repair:
		later.Kind = CIRepair
	case input.Round != nil:
		later.Kind = ConflictResolution
	}
	switch {
	case input.Round != nil && input.Repair:
		later.Label = input.Round.ID + " CI repair of " + run.Value.ID
	case input.Round != nil:
		later.Label = input.Round.ID + " conflict resolution of " + run.Value.ID
	case input.Repair:
		later.Label = run.Value.ID + " CI repair"
	default:
		later.Label = run.Value.ID + " integration of " + input.TargetSHA
	}
	if !input.Repair {
		later.TargetSHA = input.TargetSHA
	}
	changes := changeObjects(input.Changes)
	print := platform.Hash(jsjson.Obj("integrate", pull.Value.ID, "head", head, "target", input.TargetSHA, "changes", changes))
	intentObject := jsjson.Obj("logicalKey", pull.Value.LogicalKey, "branch", pull.Value.Remote.Branch, "head", head,
		"base", input.TargetSHA, "changes", changes)
	intent := cstore.WriteIntent{LogicalKey: pull.Value.LogicalKey, Branch: pull.Value.Remote.Branch, Head: &head,
		Base: input.TargetSHA, Changes: input.Changes}
	var seen *FoundCommit
	about := PublicationRequest{ID: request.Value.ID, Title: request.Value.Title, Body: request.Value.Body}
	_, err = projectshandler.Perform(ctx, d.actions, projectshandler.Write[*cstore.RemotePull]{
		Actor:       actor,
		ProjectID:   projectID,
		Kind:        kind,
		Key:         key,
		TargetID:    pull.Value.ID,
		Fingerprint: print,
		Intent:      intentObject,
		// Like a publication, a new commit is admitted and sent only under the committer's current authority on
		// an active project, onto the head Milo itself published; reading an admitted one back needs neither.
		Guard: func(ctx context.Context) error {
			project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
			if err != nil {
				return err
			}
			if err := c.Active(project); err != nil {
				return err
			}
			current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
			if err != nil {
				return err
			}
			published := current.Value.PublishedHeadSHA
			if err := check(current.Value.Remote.HeadSHA == head && published != nil && *published == head, domain.Conflict); err != nil {
				return err
			}
			// Only a change its request still stands behind gets Milo's commit; a hold pauses it.
			delivered, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", current.Value.RunID)
			if err != nil {
				return err
			}
			stops, err := PullWorkStops(ctx, c.Store, d.tickets, delivered.Value, false)
			if err != nil {
				return err
			}
			if err := check(len(stops) == 0, domain.Conflict); err != nil {
				return err
			}
			return d.assertSettled(ctx, projectID, pull.Value.LogicalKey, kind, key)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (*cstore.RemotePull, error) {
			body, err := c.Store.Redact(ctx, project.ID, PublicationBody(about, run.Value, &later))
			if err != nil {
				return nil, err
			}
			written, err := c.Source.Publish(ctx, project.Connection, credential, sourceport.PublishInput{
				TaskID: later.Label, Branch: pull.Value.Remote.Branch, BaseSHA: input.TargetSHA, ExpectedHead: &head,
				ExpectedPull: &pull.Value.Remote.RemoteID, Changes: input.Changes, Title: request.Value.Title, Body: body,
				Draft: pull.Value.Remote.Draft,
			}, authorize)
			if err != nil {
				return nil, err
			}
			seen = &FoundCommit{Written: written, Now: written, Unchanged: written.HeadSHA == head}
			return written, nil
		},
		Reconcile: func(ctx context.Context) (*cstore.RemotePull, bool, error) {
			found, err := d.findCommit(ctx, project, credential, kind, pullID, intent)
			seen = found
			if err != nil || found == nil {
				return nil, false, err
			}
			return found.Written, true, nil
		},
		Result: func(remote *cstore.RemotePull) any { return jsonObject(remote) },
	})
	if err != nil {
		return nil, err
	}
	return d.recordCommit(ctx, actor, projectID, pullID, kind, input.TargetSHA, seen)
}

func nullableText(value cstore.Nullable[string]) *string {
	if text, ok := value.Get(); ok {
		return &text
	}
	return nil
}

// SettleCommit reads an integration or CI repair commit back by its receipt alone, sending nothing: one whose
// answer and immediate read were lost (unknown, or sent by an invocation that has surely ended), or one
// confirmed whose head its pull request does not record yet. Whatever the pull request record, its landing or
// the project's processing mode now show, the commit is found on its branch by exactly the tree it intended —
// also below a person's later commit — and recorded on its pull request as Milo's head, which frees its logical
// change. Answers the pull request, or nil while reads cannot establish the commit; an administrator may then
// settle it (see SettleWrite).
func (d *Delivery) SettleCommit(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	receipt, err := deliveryrecords.Require[cstore.Operation](ctx, c, "operations", id)
	if err != nil {
		return nil, err
	}
	intent, intended := receipt.Value.Intent.Get()
	kind := receipt.Value.Kind
	if err := check(receipt.Value.ProjectID == projectID && (kind == cstore.Integrate || kind == cstore.CiRepair) && intended, domain.NotFound); err != nil {
		return nil, err
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	var seen *FoundCommit
	read := func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		found, err := d.findCommit(ctx, project, credential, kind, receipt.Value.TargetID, intent)
		seen = found
		if err != nil || found == nil {
			return nil, false, err
		}
		return found.Written, true, nil
	}
	if receipt.Value.State == cstore.OperationStateConfirmed {
		// An administrator's settlement is the outcome; there is no commit of it to record.
		if _, settled := receipt.Value.Settlement.Get(); settled {
			return nil, nil
		}
		var confirmed string
		if receipt.Value.Result != nil && *receipt.Value.Result != "" {
			result, err := jsjson.Parse(*receipt.Value.Result)
			if err != nil {
				return nil, err
			}
			confirmed, _ = deliveryrecords.Member(result, "headSha").(string)
		}
		pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", receipt.Value.TargetID)
		if err != nil {
			return nil, err
		}
		if confirmed == "" || (intent.Head != nil && confirmed == *intent.Head) || slices.Contains(RecordedHeads(pull.Value), confirmed) {
			return nil, nil
		}
		if _, _, err := read(ctx); err != nil {
			return nil, err
		}
		if seen == nil || seen.Written.HeadSHA != confirmed {
			return nil, nil
		}
	} else {
		_, found, err := projectshandler.ReadBack(ctx, d.actions, receipt.Value.ID, read,
			func(remote *cstore.RemotePull) any { return jsonObject(remote) })
		if err != nil {
			return nil, err
		}
		if !found {
			return nil, nil
		}
	}
	return d.recordCommit(ctx, actor, projectID, receipt.Value.TargetID, kind, intent.Base, seen)
}

// findCommit is the Milo commit intent describes on the pull request's branch, read from the provider only. A
// head that did not move settles it only when it already holds exactly that tree, as a Git provider answers a
// commit that would change nothing; the head then keeps everything established for it. A moved head is Milo's
// commit only when its tree is exactly the target tip with the changes, so a person's push in the meantime is
// never recorded as Milo's. A person may also have committed on top of it before it was read back: its own
// commit is then the single one of the pull request's commits above the heads Milo recorded, written onto the
// head it was made onto, that holds the tree, as a publication is read back (see writtenBelow), and the commits
// above it stay the person's. Only the pull request the commit was made on counts (see OwnPull). Nil while no
// read establishes it.
func (d *Delivery) findCommit(ctx context.Context, project *cstore.Project, credential sourceport.Credential, kind cstore.OperationKind,
	pullID string, intent cstore.WriteIntent) (*FoundCommit, error) {
	c := d.ctx
	shown, err := c.Source.FindPull(ctx, target(project), credential, intent.Branch)
	if err != nil || shown == nil {
		return nil, err
	}
	own, err := d.OwnPull(ctx, project, credential, Write{Kind: kind, TargetID: pullID, Intent: &intent}, shown)
	if err != nil || own.Own == nil || !own.Mine {
		return nil, err
	}
	remote := own.Remote
	tip, err := c.Source.Snapshot(ctx, project.Connection, credential, intent.Base)
	if err != nil {
		return nil, err
	}
	holds := d.holdsTree(project, credential, tip, intent.Changes)
	if intent.Head != nil && remote.HeadSHA == *intent.Head {
		if upToDate, known := remote.UpToDate.Get(); known && !upToDate {
			return nil, nil
		}
		held, err := holds(ctx, remote.HeadSHA)
		if err != nil || !held {
			return nil, err
		}
		return &FoundCommit{Written: remote, Now: remote, Unchanged: true}, nil
	}
	held, err := holds(ctx, remote.HeadSHA)
	if err != nil {
		return nil, err
	}
	if held {
		return &FoundCommit{Written: remote, Now: remote}, nil
	}
	below := RecordedHeads(own.Own.Value)
	if intent.Head != nil && *intent.Head != "" {
		below = append(slices.Clone(below), *intent.Head)
	}
	written, err := d.writtenBelow(ctx, project, credential, remote, deliveryrecords.Unique(below), intent.Head, intent.Base, holds)
	if err != nil || written == "" {
		return nil, err
	}
	left := *remote
	left.HeadSHA = written
	return &FoundCommit{Written: &left, Now: remote}, nil
}

// recordCommit records an established integration or CI repair commit on its pull request. A head the read-back
// found unchanged already holds what the commit would have carried: it keeps its checks, tier, approvals and
// labels, and only the integration base moves with an integration. Otherwise the commit is Milo's new published
// head, which is checked, reviewed and approved again; a person's commit read back above it stays the pull
// request's current head. A head recorded already, by an earlier read, is not recorded again. The read-back may
// find the pull request already ended, as a person merged or closed it meanwhile: its merge state is then
// recorded as any read records it (see EndedMerge), and a merge recorded here for the first time is followed up
// like every other observed merge, so a person's merge keeps who merged it.
func (d *Delivery) recordCommit(ctx context.Context, actor *cstore.User, projectID, pullID string, kind cstore.OperationKind,
	targetSHA string, commit *FoundCommit) (*Pull, error) {
	c := d.ctx
	repair := kind == cstore.CiRepair
	head := commit.Written.HeadSHA
	recorded, recordedMerge := false, false
	var stored *Pull
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
		if err != nil {
			return err
		}
		var integratedBase any = targetSHA
		if repair {
			integratedBase = orNullMember(current.Object, "integratedBase")
		}
		if !commit.Unchanged && slices.Contains(RecordedHeads(current.Value), head) {
			stored = current
			return nil
		}
		recorded = true
		recordedMerge = commit.Now.State == cstore.RemotePullStateMerged && current.Value.Remote.State != cstore.RemotePullStateMerged
		ended := EndedMerge(commit.Now.State)
		next := current.Object.Clone().Set("remote", jsonObject(commit.Now))
		if commit.Unchanged {
			next.Set("integratedBase", integratedBase)
		} else {
			next.Set("publishedHeadSha", head).
				Set("publishedHeads", deliveryrecords.StringValues(deliveryrecords.Unique(append(slices.Clone(RecordedHeads(current.Value)), head)))).
				// A repair commit sits on the head; the target the branch last integrated is unchanged.
				Set("integratedBase", integratedBase).
				// A new head is checked, reviewed and approved again.
				Set("testedHeadSha", nil).Set("developmentPassed", false).Set("tierJudgment", nil).Set("tierBasis", nil).
				Set("reviewRequest", nil).Set("approvals", nil).Set("landing", nil).Set("ciRepair", nil)
			if ended == nil {
				ended = jsjson.Obj("mergeState", string(cstore.NotRequested), "mergeReasons", []any{})
			}
		}
		if ended != nil {
			for _, key := range ended.Keys() {
				value, _ := ended.Get(key)
				next.Set(key, value)
			}
		}
		next.Set("updatedAt", d.now())
		if stored, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision); err != nil {
			return err
		}
		action := "pull.integrated"
		if repair {
			action = "pull.ci_repaired"
		}
		return c.Store.Audit(ctx, projectID, actor.ID, action, pullID, d.now())
	})
	if err != nil {
		return nil, err
	}
	if recordedMerge {
		d.merged(ctx, stored, true)
	}
	// The integrated head has no review tier yet, so the previous head's tier label must not stay on it.
	if recorded && !commit.Unchanged {
		d.releaseTierLabel(ctx, actor, stored)
	}
	return deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", stored.Value.ID)
}

// Refresh reads the pull request id from its provider and records what the provider shows; a merge it records
// first is followed up (see OnMerged). One Milo recorded closed that a later pull request of the same logical
// change superseded has only an end recorded, whichever read it is — the control loop's, a management screen's, tier
// processing's or a publication's: shown open again, as a person reopened it, it keeps its closed record, so it
// never becomes the logical change's open pull request beside the later one and Milo sends nothing to it, while
// a merge of it is recorded and followed up as by any read. A record the read leaves the same is not written
// again.
func (d *Delivery) Refresh(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	c := d.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
	if err != nil {
		return nil, err
	}
	if err := check(pull.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	credential, err := d.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	remote, err := c.Source.Pull(ctx, target(project), credential, pull.Value.Remote.RemoteID)
	if err != nil {
		return nil, err
	}
	merged, flaky := false, 0
	var refreshed *Pull
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		flaky = 0
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
		if err != nil {
			return err
		}
		refreshed = current
		if remote.State == cstore.Open && current.Value.Remote.State == cstore.RemotePullStateClosed {
			pulls, err := deliveryrecords.List[cstore.PullsClass](ctx, c, "pulls", &projectID)
			if err != nil {
				return err
			}
			if slices.ContainsFunc(pulls, func(other *Pull) bool {
				return other.Value.LogicalKey == current.Value.LogicalKey && other.Value.ID != current.Value.ID &&
					other.Value.CreatedAt > current.Value.CreatedAt
			}) {
				return nil
			}
		}
		merged = remote.State == cstore.RemotePullStateMerged && current.Value.Remote.State != cstore.RemotePullStateMerged
		next, added := ObservedFlaky(ObservedPull(current.Object, jsonObject(remote)), d.now())
		flaky = added
		// Polling must observe current access and remote state without duplicating unchanged history.
		if same(next, current.Object) {
			return nil
		}
		refreshed, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next.Set("updatedAt", d.now()), current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	if merged {
		d.merged(ctx, refreshed, true)
	}
	if flaky > 0 && d.OnFlaky != nil {
		d.OnFlaky(refreshed, flaky)
	}
	return refreshed, nil
}
