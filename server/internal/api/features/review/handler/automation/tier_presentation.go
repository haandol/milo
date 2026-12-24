package automation

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/sourceproviders"
	"github.com/haandol/milo/server/internal/jsjson"
)

// tierLabels are the Milo tier labels among labels.
func tierLabels(labels []string) []string {
	owned := []string{}
	for _, label := range labels {
		if reviewtier.IsTierLabel(label) {
			owned = append(owned, label)
		}
	}
	return owned
}

// optionalNotice is a reason as an optional notice: nil for none.
func optionalNotice(reason string) *string {
	if reason == "" {
		return nil
	}
	return &reason
}

// labelled reports whether Milo records a tier label on the pull request.
func labelled(pull *cstore.PullsClass) bool {
	label, ok := pull.TierLabel.Get()
	return ok && label != ""
}

func without(list []string, item string) []string {
	kept := []string{}
	for _, value := range list {
		if value != item {
			kept = append(kept, value)
		}
	}
	return kept
}

// display shows the judged tier on the provider in display and apply: a label where supported and one comment.
// Labels outside Milo's tier namespace are kept; a tier label in it is replaced by Milo's judgment whoever
// attached it. In apply the comment also shows the approvals Milo requires and the qualified approvals it last
// counted for the head, and while no rule can hold the head (see unenforced), that the provider does not
// enforce them. A judgment that is not judged withdraws what Milo showed for an earlier state. Every write is
// keyed by the judgment it shows.
func (a *Automation) display(ctx context.Context, actor *cstore.User, pull *Pull) error {
	project, err := a.ctx.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	judgment, judged := isJudged(pull.Value)
	if !judged {
		return a.invalidateDisplay(ctx, actor, pull, reviewdomain.ReviewAgain)
	}
	// Manual review shows the tier on Milo's screen only; anything an earlier mode showed is withdrawn.
	if reviewtier.ReviewMode(project) == cstore.Manual {
		return a.withdrawDisallowed(ctx, actor, pull)
	}
	current, err := a.IsCurrent(ctx, pull)
	if err != nil {
		return err
	}
	if err := check(current, domain.Conflict); err != nil {
		return err
	}
	value := pull.Value
	version := jsjson.FormatNumber(judgment.At)
	if sourceproviders.SupportsLabels(project.Connection.Provider) {
		owned := tierLabels(value.Remote.Labels)
		tier := judgment.Tier
		if label, ok := value.TierLabel.Get(); !ok || label != judgment.Tier {
			if err := a.label(ctx, actor, project, pull, &tier, judgment.Fingerprint, version); err != nil {
				return err
			}
		} else if len(owned) != 1 || owned[0] != reviewtier.TierLabelName(judgment.Tier) {
			// A tier label someone else attached or removed since is replaced by Milo's judgment; the write is
			// keyed by the pull request revision that observed it, so each such change is answered once.
			if err := a.label(ctx, actor, project, pull, &tier, judgment.Fingerprint,
				version+":"+jsjson.FormatNumber(value.Revision)); err != nil {
				return err
			}
		}
	}
	required := approval.Required(judgment, &value.Remote)
	var approvals *reviewdomain.Approvals
	if reviewtier.ReviewMode(project) == cstore.Apply {
		approvals = &reviewdomain.Approvals{Required: required}
		if counted, ok := value.Approvals.Get(); ok && counted.HeadSHA == value.Remote.HeadSHA && counted.Required == required {
			approved := float64(len(counted.Approvers))
			approvals.Approved = &approved
		}
	}
	reason, err := a.unenforced(ctx, project, value)
	if err != nil {
		return err
	}
	// A count can return to an earlier value on the same judgment, so its writes are keyed by the revision.
	commentVersion := version
	if approvals != nil {
		commentVersion = version + ":" + jsjson.FormatNumber(value.Revision)
	}
	return a.comment(ctx, actor, project, pull, reviewdomain.TierCommentBody(judgment, approvals, optionalNotice(reason)), judgment.Fingerprint,
		commentVersion, true)
}

// invalidateDisplay withdraws what Milo showed for an earlier state: its tier label is removed and its comment
// says that no tier applies, so an earlier tier never stands for code that was not reviewed. While no rule can
// hold the head (see unenforced), the comment says so as well. A pull request Milo has shown no tier on gets
// that notice alone (see showUntiered).
func (a *Automation) invalidateDisplay(ctx context.Context, actor *cstore.User, pull *Pull, reason string) error {
	project, err := a.ctx.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	if labelled(pull.Value) {
		if err := a.ReleaseTierLabel(ctx, actor, pull); err != nil {
			return err
		}
	}
	latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", pull.Value.ID)
	if err != nil {
		return err
	}
	// The judgment withdrawn here exempts no head.
	unjudged := *latest.Value
	unjudged.TierJudgment = cstore.Null[cstore.PullTierJudgment]()
	reasonNotice, err := a.unenforced(ctx, project, &unjudged)
	if err != nil {
		return err
	}
	if comment, ok := latest.Value.TierComment.Get(); !ok || slices.Contains(reviewdomain.Untiered, comment.Digest) {
		return a.showUntiered(ctx, actor, project, latest, optionalNotice(reasonNotice))
	}
	fingerprint := hash(jsjson.Obj("invalidated", pull.Value.ID, "head", latest.Value.Remote.HeadSHA, "revision", latest.Value.Revision))
	return a.comment(ctx, actor, project, latest, reviewdomain.InvalidatedCommentBody(reason, optionalNotice(reasonNotice)), fingerprint,
		jsjson.FormatNumber(latest.Value.Revision), false)
}

// showUntiered shows why the provider enforces no approvals for the head (notice) on a pull request Milo has
// shown no tier on: without a Milo comment, one naming no tier is written only while the notice applies, and
// once it no longer does, that comment is written again without it. Nothing is written while the project is
// not active.
func (a *Automation) showUntiered(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, notice *string) error {
	_, commented := pull.Value.TierComment.Get()
	if (!commented && notice == nil) || project.Status != cstore.ProjectStatusActive {
		return nil
	}
	body := reviewdomain.UntieredCommentBody(notice)
	return a.comment(ctx, actor, project, pull, body, hash(jsjson.Obj("untiered", pull.Value.ID, "body", body)), "untiered", false)
}

// comment writes the one Milo tier comment of the pull request with body, receipted under the comment's digest
// and version and read back; current marks a comment showing the current judgment's tier, which is written only
// while that judgment stands. A comment Milo records with the same digest is left as it is.
func (a *Automation) comment(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, body, fingerprint, version string,
	current bool) error {
	c := a.ctx
	digest := hash(body)
	value := pull.Value
	recorded, commented := value.TierComment.Get()
	if commented && recorded.Digest == digest {
		return nil
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	remote := &value.Remote
	reconcile := func(ctx context.Context) (string, bool, error) {
		found, err := c.Source.TierComment(ctx, project.Connection, credential, remote)
		if err != nil {
			return "", false, err
		}
		if found != nil && hash(found.Body) == digest {
			return found.ID, true, nil
		}
		return "", false, nil
	}
	key, err := a.actions.Sequenced(ctx, project.ID, cstore.OperationKindTierComment, value.ID+":"+digest+":"+version)
	if err != nil {
		return err
	}
	commentID, err := projectshandler.Perform(ctx, a.actions, projectshandler.Write[string]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.OperationKindTierComment,
		Key:         key,
		TargetID:    value.ID,
		Fingerprint: fingerprint,
		TierWrite:   jsjson.Obj("kind", "tier_comment", "digest", digest, "shows", current),
		Guard: func(ctx context.Context) error {
			latest, err := c.Project(ctx, actor.ID, project.ID, cstore.Contributor)
			if err != nil {
				return err
			}
			if err := c.Active(latest); err != nil {
				return err
			}
			if !current {
				return nil
			}
			stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", value.ID)
			if err != nil {
				return err
			}
			standing, err := a.IsCurrent(ctx, stored)
			if err != nil {
				return err
			}
			return check(standing, domain.Conflict)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (string, error) {
			// Written again only if it is no longer there (see projectshandler.Actions.Sequenced).
			if reviewdomain.Again(key) {
				shown, found, err := reconcile(ctx)
				if err != nil {
					return "", err
				}
				if found {
					return shown, nil
				}
			}
			var existing *string
			if commented {
				existing = &recorded.ID
			} else {
				found, err := c.Source.TierComment(ctx, project.Connection, credential, remote)
				if err != nil {
					return "", err
				}
				if found != nil {
					existing = &found.ID
				}
			}
			if _, err := c.Source.UpsertTierComment(ctx, project.Connection, credential, remote, existing, body, authorize); err != nil {
				return "", err
			}
			observed, found, err := reconcile(ctx)
			if err != nil {
				return "", err
			}
			if err := check(found, domain.OutcomeUnknown); err != nil {
				return "", err
			}
			return observed, nil
		},
		Reconcile: reconcile,
	})
	if err != nil {
		return err
	}
	return a.record(ctx, value.ID, jsjson.Obj("tierComment", jsjson.Obj("id", commentID, "digest", digest, "shows", current)),
		projectshandler.ReceiptID(project.ID, cstore.OperationKindTierComment, key), nil)
}

// label leaves exactly the label of tier (none for nil) among the Milo tier labels of the pull request,
// receipted under its head, tier and version and read back; a tier label is written only while the judgment it
// shows stands.
func (a *Automation) label(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, tier *cstore.PullTierLabel,
	fingerprint, version string) error {
	c := a.ctx
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	value := pull.Value
	desired, tierName := "", "none"
	if tier != nil {
		desired, tierName = reviewtier.TierLabelName(*tier), string(*tier)
	}
	reconcile := func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		remote, err := c.Source.Pull(ctx, target(project), credential, value.Remote.RemoteID)
		if err != nil {
			return nil, false, err
		}
		owned := tierLabels(remote.Labels)
		shown := len(owned) == 0
		if desired != "" {
			shown = len(owned) == 1 && owned[0] == desired
		}
		if !shown {
			return nil, false, nil
		}
		return remote, true, nil
	}
	key, err := a.actions.Sequenced(ctx, project.ID, cstore.OperationKindTierLabel, value.ID+":"+value.Remote.HeadSHA+":"+tierName+":"+version)
	if err != nil {
		return err
	}
	var tierWrite *jsjson.Object
	if tier != nil {
		tierWrite = jsjson.Obj("kind", "tier_label", "tier", string(*tier))
	}
	_, err = projectshandler.Perform(ctx, a.actions, projectshandler.Write[*cstore.RemotePull]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.OperationKindTierLabel,
		Key:         key,
		TargetID:    value.ID,
		Fingerprint: fingerprint,
		TierWrite:   tierWrite,
		Guard: func(ctx context.Context) error {
			latest, err := c.Project(ctx, actor.ID, project.ID, cstore.Contributor)
			if err != nil {
				return err
			}
			if err := c.Active(latest); err != nil {
				return err
			}
			if tier == nil {
				return nil
			}
			stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", value.ID)
			if err != nil {
				return err
			}
			standing, err := a.IsCurrent(ctx, stored)
			if err != nil {
				return err
			}
			return check(standing, domain.Conflict)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (*cstore.RemotePull, error) {
			if reviewdomain.Again(key) {
				shown, found, err := reconcile(ctx)
				if err != nil {
					return nil, err
				}
				if found {
					return shown, nil
				}
			}
			if err := c.Source.SetTierLabel(ctx, project.Connection, credential, &value.Remote, tier, authorize); err != nil {
				return nil, err
			}
			observed, found, err := reconcile(ctx)
			if err != nil {
				return nil, err
			}
			if err := check(found, domain.OutcomeUnknown); err != nil {
				return nil, err
			}
			return observed, nil
		},
		Reconcile: reconcile,
		Result:    func(remote *cstore.RemotePull) any { return deliveryrecords.JSONValue(remote) },
	})
	if err != nil {
		return err
	}
	var recorded any
	if tier != nil {
		recorded = string(*tier)
	}
	return a.record(ctx, value.ID, jsjson.Obj("tierLabel", recorded), projectshandler.ReceiptID(project.ID, cstore.OperationKindTierLabel, key), nil)
}

// ReleaseTierLabel removes the tier label Milo confirmed for an earlier diff; composed into delivery by the
// service wiring. A provider without labels has none to remove.
func (a *Automation) ReleaseTierLabel(ctx context.Context, actor *cstore.User, pull *Pull) error {
	if !labelled(pull.Value) {
		return nil
	}
	project, err := a.ctx.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	if !sourceproviders.SupportsLabels(project.Connection.Provider) {
		return nil
	}
	return a.label(ctx, actor, project, pull, nil, hash(jsjson.Obj("release", pull.Value.ID, "head", pull.Value.Remote.HeadSHA)),
		jsjson.FormatNumber(pull.Value.Revision))
}

// showWait records why Milo waits for or never merges a judged pull request (state: a reviewer shortage, a
// weakening change), with the approvals it counted (nil for none), unless the record shows that already: the
// same approvals, and every one of reasons under state, or under blocked.
func (a *Automation) showWait(ctx context.Context, id string, state cstore.PullMergeState, reasons []string, approvals *cstore.ApprovalCount) error {
	current, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", id)
	if err != nil {
		return err
	}
	shown := (current.Value.MergeState == state || current.Value.MergeState == cstore.Blocked) &&
		!slices.ContainsFunc(reasons, func(reason string) bool { return !slices.Contains(current.Value.MergeReasons, reason) }) &&
		(approvals == nil || same(orNull(deliveryrecords.Member(current.Object, "approvals")), approvalObject(approvals)))
	if shown {
		return nil
	}
	changes := jsjson.NewObject()
	if approvals != nil {
		changes.Set("approvals", approvalObject(approvals))
	}
	changes.Set("mergeState", string(state)).Set("mergeReasons", deliveryrecords.StringValues(reasons))
	return a.record(ctx, id, changes, "", nil)
}

// showEnforcement keeps the reason a pull request's head has no provider enforcement (see unenforced) shown
// while it holds, and drops it once it no longer does: among the merge reasons Milo's screen shows, and on an
// open pull request that has no Milo comment while the reason holds, or whose Milo comment shows no tier and
// carries the other notice.
func (a *Automation) showEnforcement(ctx context.Context, actor *cstore.User, pull *Pull) (*Pull, error) {
	c := a.ctx
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", pull.Value.ProjectID)
	if err != nil {
		return nil, err
	}
	reason, err := a.unenforced(ctx, project, pull.Value)
	if err != nil {
		return nil, err
	}
	stale := reviewdomain.NoticeOnly.With
	if reason != "" {
		stale = reviewdomain.NoticeOnly.Without
	}
	outdated := reason != ""
	if comment, ok := pull.Value.TierComment.Get(); ok {
		outdated = slices.Contains(stale, comment.Digest)
	}
	if pull.Value.Remote.State == cstore.Open && outdated {
		if err := a.invalidateDisplay(ctx, actor, pull, reviewdomain.ReviewAgain); err != nil {
			return nil, err
		}
	}
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		if slices.Contains(current.Value.MergeReasons, reviewdomain.Unenforced) == (reason != "") {
			return nil
		}
		reasons := without(current.Value.MergeReasons, reviewdomain.Unenforced)
		if reason != "" {
			reasons = append(slices.Clone(current.Value.MergeReasons), reason)
		}
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls",
			current.Object.Clone().Set("mergeReasons", deliveryrecords.StringValues(reasons)).Set("updatedAt", c.Now()), current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	return deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
}

// ShowAdministered shows on an open pull request of an active project in apply whether Milo stops merging and
// landing it because the project has no enabled administrator (missing): Milo's screen shows blocked with that
// reason beside the others, and once an administrator is back the reason is dropped. Writes nothing when the
// record shows that already.
func (a *Automation) ShowAdministered(ctx context.Context, id string, missing bool) error {
	c := a.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
		if err != nil {
			return err
		}
		value := current.Value
		shown := slices.Contains(value.MergeReasons, reviewdomain.NoAdministrator)
		if missing {
			project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", value.ProjectID)
			if err != nil {
				return err
			}
			applies := value.Remote.State == cstore.Open && project.Status == cstore.ProjectStatusActive &&
				reviewtier.ReviewMode(project) == cstore.Apply
			if !applies || (shown && value.MergeState == cstore.Blocked) {
				return nil
			}
			reasons := append(without(value.MergeReasons, reviewdomain.NoAdministrator), reviewdomain.NoAdministrator)
			_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("mergeState", string(cstore.Blocked)).
				Set("mergeReasons", deliveryrecords.StringValues(reasons)).Set("updatedAt", c.Now()), value.Revision)
			return err
		}
		if !shown {
			return nil
		}
		state := cstore.NotRequested
		if value.MergeState == cstore.PullMergeStateMerged {
			state = cstore.PullMergeStateMerged
		}
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", current.Object.Clone().Set("mergeState", string(state)).
			Set("mergeReasons", deliveryrecords.StringValues(without(value.MergeReasons, reviewdomain.NoAdministrator))).Set("updatedAt", c.Now()), value.Revision)
		return err
	})
}
