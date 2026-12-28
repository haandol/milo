package automation

import (
	"context"
	"slices"

	runtimecontract "github.com/haandol/milo/server/internal/contract/runtime"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons tier processing shows while it waits.
const (
	checkPending  = "새 head의 개발 검사를 기다립니다."
	reviewPending = "리뷰 작업을 기다립니다."
	// checkFailed is why a head whose re-check failed gets no review.
	checkFailed = "새 head가 등록 검사를 통과하지 못해 리뷰하지 않습니다. 검사를 통과하는 커밋이 올라오면 다시 진행합니다."
	// snapshotUnread is why the diff-based perspectives of a live judgment stay unknown; the provider's error is
	// not recorded.
	snapshotUnread = "변경 조회에 실패했습니다."
)

// AfterPullTask continues tier processing after a review or re-check ended, under its requester's or an
// administrator's authority (see Reconciler); a landing round's end is followed by landing.
func (a *Automation) AfterPullTask(ctx context.Context, run *cstore.RunsClass) error {
	task := run.PullTask
	if task == nil {
		return nil
	}
	pull, err := deliveryrecords.Get[cstore.PullsClass](ctx, a.ctx, "pulls", task.PullID)
	if err != nil || pull == nil || pull.Value.Remote.State != cstore.Open {
		return err
	}
	if run.Kind == cstore.PullCheck {
		if err := a.RecordCheck(ctx, pull.Value.ID, run); err != nil {
			return err
		}
	}
	actor, err := a.Reconciler(ctx, pull)
	if err != nil {
		return err
	}
	switch run.Kind {
	case cstore.PullLand:
		if actor != nil {
			return a.landing.Resolved(ctx, actor, run)
		}
		return nil
	case cstore.PullRepair:
		if actor != nil {
			return a.landing.Repaired(ctx, actor, run)
		}
		return nil
	}
	if actor != nil {
		_, err = a.Classify(ctx, actor, pull.Value.ProjectID, pull.Value.ID)
	}
	return err
}

// RecordCheck records a completed re-check as the development result of its head. It is read again from the
// run on every pass, so a lost completion hook or a restart cannot leave the head unchecked.
func (a *Automation) RecordCheck(ctx context.Context, pullID string, run *cstore.RunsClass) error {
	task := run.PullTask
	if task == nil || run.Kind != cstore.PullCheck || run.Status != cstore.RunStatusCompleted {
		return nil
	}
	c := a.ctx
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", run.Profile.ID)
	if err != nil {
		return err
	}
	passed := domain.RecordedChecksPassed(profile.Checks, run.Checks)
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pullID)
		if err != nil {
			return err
		}
		if current.Value.Remote.HeadSHA != task.HeadSHA {
			return nil
		}
		tested := current.Value.TestedHeadSHA
		if tested != nil && *tested == task.HeadSHA && current.Value.DevelopmentPassed == passed {
			return nil
		}
		next := current.Object.Clone().Set("testedHeadSha", task.HeadSHA).Set("developmentPassed", passed).Set("updatedAt", c.Now())
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision)
		return err
	})
}

// remoteOf is a pull request's remote state as stored.
func remoteOf(pull *Pull) *jsjson.Object {
	remote, _ := deliveryrecords.Member(pull.Object, "remote").(*jsjson.Object)
	return remote
}

// IsCurrent reports whether the pull request's tier judgment belongs to its exact remote state and inputs.
func (a *Automation) IsCurrent(ctx context.Context, pull *Pull) (bool, error) {
	judgment, ok := pull.Value.TierJudgment.Get()
	if !ok {
		return false, nil
	}
	fingerprint, err := a.fingerprint(ctx, pull.Value.ProjectID, remoteOf(pull))
	if err != nil {
		return false, err
	}
	return judgment.Fingerprint == fingerprint, nil
}

// Classify establishes the tier of one Milo pull request for its current remote state: a re-check of a head
// Milo did not verify, the isolated review unless that re-check failed, the control service's facts and the tier synthesis. Then the tier
// is displayed and reviewers are requested as the project's processing mode allows. A head behind its target
// that Milo integrates the target into itself gets neither re-check nor review: the integrated head that
// replaces it does. Until a head has a judged tier, CodeCommit's approval rule holds it to the high count, also
// a head this processing skips or defers or whose review stopped. While no rule can hold the head, its merge
// reasons say so.
func (a *Automation) Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	pull, err := a.Process(ctx, actor, projectID, id)
	if err != nil {
		return nil, err
	}
	return a.showEnforcement(ctx, actor, pull)
}

// requirePull is the stored pull request.
func (a *Automation) requirePull(ctx context.Context, id string) (*Pull, error) {
	return deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", id)
}

// Process is one pass of tier processing for a pull request; see Classify.
func (a *Automation) Process(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	c := a.ctx
	pull, err := a.delivery.Refresh(ctx, actor, projectID, id)
	if err != nil {
		return nil, err
	}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	// A merged pull request keeps the judgment it merged with as its record: a revert or defect found later is
	// linked to it, and nothing is displayed, requested or merged for it any more.
	if pull.Value.Remote.State == cstore.RemotePullStateMerged {
		return pull, nil
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return nil, err
	}
	ineligible, err := a.ineligible(ctx, project, pull, run)
	if err != nil {
		return nil, err
	}
	if ineligible != nil && !ineligible.Stopped {
		if err := a.invalidateDisplay(ctx, actor, pull, ineligible.Reason); err != nil {
			return nil, err
		}
		if err := a.record(ctx, pull.Value.ID, jsjson.Obj("tierJudgment", nil, "tierBasis", nil, "mergeState", "not_requested",
			"mergeReasons", []any{ineligible.Reason}), "", nil); err != nil {
			return nil, err
		}
		// A head tier processing skips (a stale baseline, a newer input revision) is still held on CodeCommit.
		a.holdUnjudged(ctx, actor, project, run.Value, id, false)
		return a.requirePull(ctx, id)
	}
	fingerprint, err := a.fingerprint(ctx, projectID, remoteOf(pull))
	if err != nil {
		return nil, err
	}
	judgment, judged := pull.Value.TierJudgment.Get()
	stale := !judged || judgment.Fingerprint != fingerprint
	if ineligible != nil {
		if _, err := a.cancelled(ctx, actor, project, pull, run, ineligible.Reason, fingerprint); err != nil {
			return nil, err
		}
		// A stopped review still holds a new head on CodeCommit, with the rule alone.
		a.holdUnjudged(ctx, actor, project, run.Value, id, false)
		return a.requirePull(ctx, id)
	}
	unread := false
	if basis, ok := pull.Value.TierBasis.Get(); ok && basis.Facts.Unread != nil && *basis.Facts.Unread != "" {
		unread = true
	}
	// A judgment whose snapshots could not be read is judged again on the same state once they can be.
	if stale || unread {
		// A tier shown or recorded for an earlier state must not stand for this one while it is reviewed again:
		// the provider display is withdrawn and the stored judgment cleared, so no reader shows the stale tier.
		if stale {
			if err := a.invalidateDisplay(ctx, actor, pull, reviewdomain.ReviewAgain); err != nil {
				return nil, err
			}
			if err := a.record(ctx, pull.Value.ID, jsjson.Obj("tierJudgment", nil, "tierBasis", nil), "", nil); err != nil {
				return nil, err
			}
		}
		// In apply mode Milo integrates a target that moved into the pull request itself. A judgment of the head
		// behind it could never merge, since it rests on the target tip: the re-check and the review wait for
		// the head that contains the target, and the head that is replaced is held meanwhile with the rule
		// alone.
		if stale {
			integrates, err := a.landing.Integrates(ctx, project, pull)
			if err != nil {
				return nil, err
			}
			if integrates {
				a.holdUnjudged(ctx, actor, project, run.Value, id, false)
				if err := a.record(ctx, pull.Value.ID, jsjson.Obj("mergeState", "integration_needed",
					"mergeReasons", []any{reviewdomain.IntegrateFirst}), "", nil); err != nil {
					return nil, err
				}
				return a.requirePull(ctx, id)
			}
		}
		var stopped *string
		var review *Run
		pending := ""
		err := func() error {
			// On CodeCommit a head that is not judged yet needs the high tier's approvals meanwhile. The hold
			// names its reviewers only while the head's review goes on; a review that cannot start gets the
			// rule alone.
			defer func() {
				if stale {
					a.holdUnjudged(ctx, actor, project, run.Value, id, stopped == nil && (pending != "" || review != nil))
				}
			}()
			remote := &pull.Value.Remote
			if tested := pull.Value.TestedHeadSHA; tested == nil || *tested != remote.HeadSHA {
				check, err := a.task(ctx, actor, project, pull, cstore.PullCheck, a.checkFingerprint(project, remote))
				if err != nil {
					return err
				}
				switch check.state {
				case taskPending:
					pending = checkPending
				case taskStopped:
					reason := check.reason
					stopped = &reason
				default:
					if err := a.RecordCheck(ctx, pull.Value.ID, check.run.Value); err != nil {
						return err
					}
				}
			}
			if stopped == nil && pending == "" {
				// A head that fails the project's checks is not worth a review: it cannot merge as it is.
				checked, err := a.requirePull(ctx, pull.Value.ID)
				if err != nil {
					return err
				}
				if tested := checked.Value.TestedHeadSHA; tested != nil && *tested == remote.HeadSHA && !checked.Value.DevelopmentPassed {
					reason := checkFailed
					stopped = &reason
				}
			}
			if stopped == nil && pending == "" {
				outcome, err := a.task(ctx, actor, project, pull, cstore.RunKindPullReview, fingerprint)
				if err != nil {
					return err
				}
				switch outcome.state {
				case taskPending:
					pending = reviewPending
				case taskStopped:
					reason := outcome.reason
					stopped = &reason
				default:
					review = outcome.run
				}
			}
			return nil
		}()
		if err != nil {
			return nil, err
		}
		if pending != "" {
			return a.waiting(ctx, pull.Value.ID, pending)
		}
		if err := a.judge(ctx, project, pull, run, review, stopped, fingerprint); err != nil {
			return nil, err
		}
	}
	judgedPull, err := a.requirePull(ctx, id)
	if err != nil {
		return nil, err
	}
	// A stopped head keeps its hold: one refused on an earlier pass is written now.
	if standing, ok := judgedPull.Value.TierJudgment.Get(); ok && standing.Status == cstore.Stopped {
		a.holdUnjudged(ctx, actor, project, run.Value, id, false)
	}
	if err := a.display(ctx, actor, judgedPull); err != nil {
		return nil, err
	}
	latest, err := a.requirePull(ctx, id)
	if err != nil {
		return nil, err
	}
	if err := a.Request(ctx, actor, latest); err != nil {
		return nil, err
	}
	return a.requirePull(ctx, id)
}

// Raise sets a human raise as the minimum tier of an open pull request while it stays open; only a higher tier
// can be set. The caller's project access and authority are checked before anything about the pull request's
// state, so a caller without them gets the same refusal whatever that state is. The pull request is open as
// Milo records it and as the provider shows it right before the write, so a merged pull request keeps the tier
// it merged with as its record. The tier processing the raise asks for follows (see refloored).
func (a *Automation) Raise(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (*Pull, error) {
	input, ok := inputObject(raw, "tier")
	if !ok {
		return nil, invalid()
	}
	tier, ok := tierChoice(input, "tier")
	if !ok {
		return nil, invalid()
	}
	c := a.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return nil, err
	}
	stored, err := a.requirePull(ctx, id)
	if err != nil {
		return nil, err
	}
	if err := check(stored.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := a.raiser(ctx, actor, stored); err != nil {
		return nil, err
	}
	pull, err := a.endedOnProvider(ctx, actor, stored)
	if err != nil {
		return nil, err
	}
	above := func(pull *cstore.PullsClass) error {
		if judgment, ok := pull.TierJudgment.Get(); ok && !domain.TierAbove(tier, judgment.Tier) {
			return invalid()
		}
		if floor, ok := pull.TierFloor.Get(); ok && !domain.TierAbove(tier, floor.Tier) {
			return invalid()
		}
		return nil
	}
	if err := above(pull.Value); err != nil {
		return nil, err
	}
	err = c.Write(ctx, actor.ID, projectID, "pull.tier_raised", id, func(ctx context.Context) error {
		// A concurrent raise may have set a higher floor meanwhile; a raise never lowers one.
		latest, err := a.requirePull(ctx, id)
		if err != nil {
			return err
		}
		if err := a.raiser(ctx, actor, latest); err != nil {
			return err
		}
		if err := check(latest.Value.Remote.State == cstore.Open, domain.Conflict); err != nil {
			return err
		}
		if err := above(latest.Value); err != nil {
			return err
		}
		return a.refloor(ctx, id, jsjson.Obj("tier", string(tier), "actorId", actor.ID, "at", float64(c.Now())))
	})
	if err != nil {
		return nil, err
	}
	return a.refloored(ctx, projectID, id)
}

// Withdraw withdraws the raise that is the floor of an open pull request: the person who raised it while they
// still have contributor access, or an administrator. The authority and the open state are checked again
// inside the write, and the write removes only the raise the call was made about: a raise that took its place
// meanwhile stays and the call is refused with conflict. A merged or closed pull request keeps the tier it
// ended with as its record. The tier processing the withdrawal asks for follows (see refloored).
func (a *Automation) Withdraw(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	c := a.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return nil, err
	}
	pull, err := a.requirePull(ctx, id)
	if err != nil {
		return nil, err
	}
	floor, raised := pull.Value.TierFloor.Get()
	if err := check(pull.Value.ProjectID == projectID && raised, domain.NotFound); err != nil {
		return nil, err
	}
	if err := a.withdrawer(ctx, actor, projectID, &floor); err != nil {
		return nil, err
	}
	if _, err := a.endedOnProvider(ctx, actor, pull); err != nil {
		return nil, err
	}
	err = c.Write(ctx, actor.ID, projectID, "pull.tier_withdrawn", id, func(ctx context.Context) error {
		latest, err := a.requirePull(ctx, id)
		if err != nil {
			return err
		}
		current, ok := latest.Value.TierFloor.Get()
		if err := check(ok && current.Tier == floor.Tier && current.ActorID == floor.ActorID && current.At == floor.At, domain.Conflict); err != nil {
			return err
		}
		if err := a.withdrawer(ctx, actor, projectID, &current); err != nil {
			return err
		}
		if err := check(latest.Value.Remote.State == cstore.Open, domain.Conflict); err != nil {
			return err
		}
		return a.refloor(ctx, id, nil)
	})
	if err != nil {
		return nil, err
	}
	return a.refloored(ctx, projectID, id)
}

// endedOnProvider is the pull request a raise or withdrawal of stored's floor is about, read from the provider
// under the caller's authority once Milo's record shows it open: refused (not_found) when either shows it
// ended, and refused with the read's error, changing nothing, while the provider cannot be read.
func (a *Automation) endedOnProvider(ctx context.Context, actor *cstore.User, stored *Pull) (*Pull, error) {
	if err := check(stored.Value.Remote.State == cstore.Open, domain.NotFound); err != nil {
		return nil, err
	}
	pull, err := a.delivery.Refresh(ctx, actor, stored.Value.ProjectID, stored.Value.ID)
	if err != nil {
		return nil, err
	}
	if err := check(pull.Value.Remote.State == cstore.Open, domain.NotFound); err != nil {
		return nil, err
	}
	return pull, nil
}

// refloored is the tier processing a recorded raise or withdrawal asks for, under the authority reconciliation
// uses, not the caller's. While nobody qualifies, or when the processing fails, the answer is the recorded pull
// request and the processing waits for a later pass.
func (a *Automation) refloored(ctx context.Context, projectID, id string) (*Pull, error) {
	stored, err := a.requirePull(ctx, id)
	if err != nil {
		return nil, err
	}
	reconciler, err := a.Reconciler(ctx, stored)
	if err != nil {
		return nil, err
	}
	if reconciler != nil {
		// The floor change is recorded; the next pass of the pull request processes it.
		if classified, err := a.Classify(ctx, reconciler, projectID, id); err == nil {
			return classified, nil
		}
	}
	return a.requirePull(ctx, id)
}

// withdrawer checks who may withdraw floor now: a project administrator, or its raiser with contributor
// access.
func (a *Automation) withdrawer(ctx context.Context, actor *cstore.User, projectID string, floor *cstore.TierFloor) error {
	c := a.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return err
	}
	role, err := c.Role(ctx, actor.ID, projectID)
	if err != nil {
		return err
	}
	if role == cstore.Admin {
		return nil
	}
	return check(floor.ActorID == actor.ID, domain.Forbidden)
}

// raiser checks who may raise the pull request's tier: a project administrator, or the assignee of the
// request whose change it delivers.
func (a *Automation) raiser(ctx context.Context, actor *cstore.User, pull *Pull) error {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	role, err := c.Role(ctx, actor.ID, project.ID)
	if err != nil {
		return err
	}
	if role == cstore.Admin {
		return nil
	}
	run, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return err
	}
	var request *cstore.WorkRequest
	if run.RequestID != nil && *run.RequestID != "" {
		if request, err = deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *run.RequestID); err != nil {
			return err
		}
	}
	return check(request != nil && request.AssigneeID != nil && *request.AssigneeID == actor.ID, domain.Forbidden)
}

// refloor writes floor (nil for none) as the pull request's floor, with its judgment synthesized again from
// its stored basis.
func (a *Automation) refloor(ctx context.Context, id string, floor *jsjson.Object) error {
	c := a.ctx
	current, err := a.requirePull(ctx, id)
	if err != nil {
		return err
	}
	var floorValue any
	var floorRule *cstore.TierFloor
	if floor != nil {
		floorValue = floor
		floorRule = &cstore.TierFloor{}
		if err := deliveryrecords.DecodeJSON(floor, floorRule); err != nil {
			return err
		}
	}
	judgment := orNull(deliveryrecords.Member(current.Object, "tierJudgment"))
	stored, judged := current.Value.TierJudgment.Get()
	if basis, ok := current.Value.TierBasis.Get(); judged && ok {
		storedBasis := deliveryrecords.Member(current.Object, "tierBasis")
		synthesis := reviewtier.JudgeTier(&basis, floorRule)
		judgment = fixedJudgment(judgedTier(&synthesis, floorValue, deliveryrecords.Member(storedBasis, "review"),
			deliveryrecords.Member(storedBasis, "assessment"), deliveryrecords.Member(storedBasis, "facts", "extraHigh"),
			basis.Facts.PreExistingDefects), stored.Fingerprint, stored.HeadSHA, float64(c.Now()))
	}
	next := current.Object.Clone().Set("tierFloor", floorValue).Set("tierJudgment", judgment).Set("updatedAt", c.Now())
	_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision)
	return err
}

// ineligible is why a pull request gets no tier processing now, nil when it does. A cancelled run or request
// is a stop: the review or re-check cannot start or finish, so the pull request stays high with the reason
// instead of losing its judgment.
func (a *Automation) ineligible(ctx context.Context, project *cstore.Project, pull *Pull, run *Run) (*Ineligibility, error) {
	not := func(reason string) (*Ineligibility, error) { return &Ineligibility{Reason: reason}, nil }
	delivered := run.Value
	if delivered.Kind == cstore.RunKindBaseline {
		return not("기준선 초기화 PR은 수동 검토 대상이며 등급을 매기지 않습니다.")
	}
	if delivered.Kind != cstore.RunKindChange || delivered.RequestID == nil || *delivered.RequestID == "" {
		return not("Milo가 요청 처리에서 전달한 PR만 등급을 매깁니다.")
	}
	if project.Status != cstore.ProjectStatusActive {
		return not("프로젝트가 실행 가능 상태가 아닙니다.")
	}
	remote := &pull.Value.Remote
	if remote.State != cstore.Open {
		return not("열린 PR이 아닙니다.")
	}
	// Also once a person took it out of draft: people review and merge a bootstrap change.
	if domain.BootstrapChange(delivered.Kind, delivered.Profile.Checks) {
		return not(reviewdomain.BootstrapUntiered)
	}
	if remote.Draft {
		return not("Draft PR은 등급 처리와 병합 대상이 아닙니다.")
	}
	if remote.BaseBranch != project.Connection.Branch {
		return not("연결 브랜치를 대상으로 하지 않는 PR입니다.")
	}
	if delivered.CancelRequested {
		return &Ineligibility{Reason: "실행이 중단되었습니다.", Stopped: true}, nil
	}
	c := a.ctx
	request, err := deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *delivered.RequestID)
	if err != nil {
		return nil, err
	}
	if request.State == cstore.WorkRequestStateCancelled {
		return &Ineligibility{Reason: "원본 요청이 취소되었습니다.", Stopped: true}, nil
	}
	successor, err := requestshandler.SuccessorRevision(ctx, c.Store, request)
	if err != nil {
		return nil, err
	}
	if successor != nil {
		return not("같은 요청의 새 입력 개정이 있어 이 PR의 등급을 매기지 않습니다.")
	}
	var baseline *cstore.Baseline
	if project.BaselineID != nil && *project.BaselineID != "" {
		if baseline, err = get[cstore.Baseline](ctx, c, "baselines", *project.BaselineID); err != nil {
			return nil, err
		}
	}
	if baseline == nil || baseline.Status != cstore.BaselineStatusAdopted || baseline.AdoptedSHA == nil || *baseline.AdoptedSHA != remote.BaseSHA {
		return not("현재 대상 커밋에 채택한 기준선이 필요합니다.")
	}
	return nil, nil
}

// cancelled stops the pull request's review: Milo's screen shows high with the reason and that a person
// handles it, and Milo writes nothing tier-related on the provider here. Only what Milo showed for an earlier
// state is withdrawn, once; what it showed for this exact state stays as it was.
func (a *Automation) cancelled(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, run *Run, reason,
	fingerprint string) (*Pull, error) {
	judgment, judged := pull.Value.TierJudgment.Get()
	same := judged && judgment.Fingerprint == fingerprint
	if !same {
		if err := a.invalidateDisplay(ctx, actor, pull, reviewdomain.ReviewAgain); err != nil {
			return nil, err
		}
	}
	if !same || judgment.Status != cstore.Stopped || len(judgment.Reasons) == 0 || judgment.Reasons[0] != reason {
		if err := a.judge(ctx, project, pull, run, nil, &reason, fingerprint); err != nil {
			return nil, err
		}
	}
	return a.requirePull(ctx, pull.Value.ID)
}

// judge records the control service's facts, the synthesis and their basis, only for the same remote state.
func (a *Automation) judge(ctx context.Context, project *cstore.Project, pull *Pull, delivered *Run, review *Run, stopped *string,
	fingerprint string) error {
	c := a.ctx
	active, err := a.activeRubric(ctx, project.ID)
	if err != nil {
		return err
	}
	var assessmentObject, revisionObject any
	var assessment *cstore.PullReview
	var revision *cstore.ReviewRevision
	if review != nil && review.Value.PullReview != nil {
		assessment = &review.Value.PullReview.Review
		revision = &review.Value.PullReview.Revision
		assessmentObject = deliveryrecords.Member(review.Object, "pullReview", "review")
		revisionObject = deliveryrecords.Member(review.Object, "pullReview", "revision")
	}
	var scenarios []cstore.BusinessScenario
	if analysis, ok := delivered.Value.AnalysisSnapshot.Get(); ok && analysis.WorkScope != nil {
		scenarios = analysis.WorkScope.Scenarios
	}
	// Scenario results cover only the change the delivered run's probes ran on: a head Milo integrated or
	// repaired afterwards, like a person's commit, is a different change until probes run on it.
	proved, _ := pull.Value.ProvedHeadSHA.Get()
	covered := len(scenarios) > 0 && reviewdomain.BusinessVerificationPassed(jsjson.MustStringify(delivered.Object)) &&
		proved != "" && pull.Value.Remote.HeadSHA == proved
	// What finished CI repair rounds of this pull request changed; their CI and test changes stay weakening.
	runs, err := listValues[cstore.RunsClass](ctx, c, "runs", project.ID)
	if err != nil {
		return err
	}
	repaired := []string{}
	for _, run := range runs {
		if run.Kind == cstore.PullRepair && run.PullTask != nil && run.PullTask.PullID == pull.Value.ID && run.Status == cstore.RunStatusCompleted {
			for _, change := range run.Changes {
				repaired = append(repaired, change.Path)
			}
		}
	}
	scenarioIDs := make([]string, len(scenarios))
	for i, scenario := range scenarios {
		scenarioIDs[i] = scenario.ID
	}
	// A scenario the evaluation accepted without a fixed probe's receipts proving it keeps the verification
	// perspective above low.
	unexecuted := []string{}
	if covered && delivered.Value.BusinessVerification != nil {
		for _, scenario := range delivered.Value.BusinessVerification.Scenarios {
			if scenario.Evidence == nil || *scenario.Evidence != cstore.Executed {
				unexecuted = append(unexecuted, scenario.ID)
			}
		}
	}
	behaviors := cstore.TierFactsBehaviors{ScenarioIDS: scenarioIDs, Covered: covered, Unexecuted: unexecuted}
	behaviorsObject := jsjson.Obj("scenarioIds", deliveryrecords.StringValues(scenarioIDs), "covered", covered, "unexecuted", deliveryrecords.StringValues(unexecuted))
	var rubric *cstore.TierRubric
	activeValue, err := active.Value()
	if err != nil {
		return err
	}
	if activeValue != nil {
		rubric = &activeValue.Rubric
	}
	facts, err := a.facts(ctx, project, &pull.Value.Remote, rubric, delivered.Value, assessment, behaviors, true, repaired)
	if err != nil {
		return err
	}
	if a.unfixedStrength {
		facts.VerificationStrength = nil
	}
	factObject := factsObject(&facts, behaviorsObject, assessmentObject)
	basis := cstore.PullTierBasis{Rubric: activeValue, Review: revision, Facts: facts, Assessment: assessment, Stopped: stopped}
	floorOf := func(pull *Pull) (any, *cstore.TierFloor) {
		floor, ok := pull.Value.TierFloor.Get()
		if !ok {
			return nil, nil
		}
		return deliveryrecords.Member(pull.Object, "tierFloor"), &floor
	}
	_, floor := floorOf(pull)
	first := reviewtier.JudgeTier(&basis, floor)
	now := float64(c.Now())
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := a.requirePull(ctx, pull.Value.ID)
		if err != nil {
			return err
		}
		recorded, err := a.fingerprint(ctx, project.ID, remoteOf(current))
		if err != nil {
			return err
		}
		if err := check(recorded == fingerprint, domain.Conflict); err != nil {
			return err
		}
		currentFloorObject, currentFloor := floorOf(current)
		synthesis := reviewtier.JudgeTier(&basis, currentFloor)
		judgment := fixedJudgment(judgedTier(&synthesis, currentFloorObject, revisionObject, assessmentObject,
			deliveryrecords.Member(factObject, "extraHigh"), facts.PreExistingDefects), fingerprint, pull.Value.Remote.HeadSHA, now)
		state := "not_requested"
		if first.Status == cstore.Stopped {
			state = "blocked"
		} else if current.Value.MergeState == cstore.PullMergeStateMerged {
			state = "merged"
		}
		next := current.Object.Clone().Set("tierJudgment", judgment).
			Set("tierBasis", tierBasisObject(active, revisionObject, factObject, assessmentObject, stopped)).
			Set("mergeState", state).Set("mergeReasons", deliveryrecords.StringValues(first.Reasons)).Set("updatedAt", c.Now())
		if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision); err != nil {
			return err
		}
		// The confirmed pre-existing defects become discovered work of the request the pull request delivers.
		if synthesis.Status != cstore.Stopped && delivered.Value.RequestID != nil {
			return requestshandler.DiscoverPreExisting(ctx, c, *delivered.Value.RequestID, synthesis.PreExistingDefects)
		}
		return nil
	})
}

// yamlValue reads YAML text as the review facts read CI pipelines, as parse(content, { prettyErrors: false })
// does, in JSON types (nil, bool, float64, string, []any or *jsjson.Object with keys in JavaScript's order);
// false when parse throws.
func yamlValue(content string) (any, bool) {
	value, err := factory.ReadYAML(content, factory.DefaultYAML)
	if err != nil {
		return nil, false
	}
	return factory.PlainValue(value), true
}

// factReaders are the parsers the review facts read pipelines and factory definitions with.
var factReaders = reviewdomain.Readers{YAML: yamlValue, Definition: profiledomain.ReadDefinition}

// facts are the control service's facts for one remote state; the adopted meaning a re-evaluation is pending
// for stays unconfirmed. For a live judgment (live, with the paths the pull request's CI repair rounds
// changed) a snapshot read that fails gives facts whose diff-based perspectives stay unknown with the failed
// read as their reason; elsewhere the failure propagates. The facts fix the project's verification strength,
// which keeps the verification perspective above low only once a check declares a kind.
func (a *Automation) facts(ctx context.Context, project *cstore.Project, remote *cstore.RemotePull, rubric *cstore.TierRubric,
	delivered *cstore.RunsClass, assessment *cstore.PullReview, behaviors cstore.TierFactsBehaviors, live bool,
	repaired []string) (cstore.TierFacts, error) {
	c := a.ctx
	credential, err := a.credential(ctx, project)
	if err != nil {
		return cstore.TierFacts{}, err
	}
	base, baseErr := c.Source.Snapshot(ctx, project.Connection, credential, remote.BaseSHA)
	head, headErr := c.Source.Snapshot(ctx, project.Connection, credential, remote.HeadSHA)
	var unread *string
	if baseErr != nil || headErr != nil {
		if !live {
			if baseErr != nil {
				return cstore.TierFacts{}, baseErr
			}
			return cstore.TierFacts{}, headErr
		}
		reason := snapshotUnread
		unread = &reason
		base = &runtimecontract.RuntimeSnapshot{SHA: remote.BaseSHA, Complete: false, Files: []runtimecontract.RuntimeSnapshotFile{}}
		head = &runtimecontract.RuntimeSnapshot{SHA: remote.HeadSHA, Complete: false, Files: []runtimecontract.RuntimeSnapshotFile{}}
	}
	var baseline *cstore.Baseline
	if project.BaselineID != nil && *project.BaselineID != "" {
		if baseline, err = get[cstore.Baseline](ctx, c, "baselines", *project.BaselineID); err != nil {
			return cstore.TierFacts{}, err
		}
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return cstore.TierFacts{}, err
	}
	state, err := a.ontologyState(ctx, project, remote)
	if err != nil {
		return cstore.TierFacts{}, err
	}
	harness := []string{}
	if baseline != nil {
		for _, change := range baseline.Changes {
			harness = append(harness, change.Path)
		}
	}
	var ontology *cstore.Ontology
	if state.ontology != nil {
		ontology = &cstore.Ontology{}
		if err := deliveryrecords.DecodeJSON(state.ontology, ontology); err != nil {
			return cstore.TierFacts{}, err
		}
	}
	var scope *cstore.WorkScope
	if delivered != nil {
		if analysis, ok := delivered.AnalysisSnapshot.Get(); ok {
			scope = analysis.WorkScope
		}
	}
	similar := []cstore.SimilarLocation{}
	weakening := []cstore.Evidence{}
	var defects []cstore.ReviewDefect
	if assessment != nil {
		similar = assessment.Similar
		weakening = assessment.Weakening.Evidence
		defects = assessment.Defects
	}
	if repaired == nil {
		repaired = []string{}
	}
	input := &reviewdomain.FactInput{Remote: *remote, Base: *base, Head: *head, Rubric: rubric, HarnessPaths: harness,
		Ontology: ontology, WorkScope: scope, Behaviors: behaviors, Checks: profile.Checks, RequiredCi: profile.RequiredCi,
		Similar: similar, WeakeningEvidence: weakening, Defects: defects, OntologyReady: state.ready, Repaired: repaired, Unread: unread}
	facts := reviewdomain.ReviewFacts(input, factReaders)
	// The project's verification strength is fixed with the facts, for reviewers to see. Once a check declares a
	// kind, a missing static check or test keeps the verification perspective above low.
	strength := domain.VerificationStrength(profile.Checks)
	facts.VerificationStrength = &strength
	// While the adopted model waits for its re-evaluation, no current meaning establishes importance.
	if state.unconfirmed {
		facts.Boundaries.Importance = cstore.ImportanceUnknown
		unconfirmed := true
		facts.Boundaries.Unconfirmed = &unconfirmed
	}
	return facts, nil
}

// adoptedModel is the project's adopted business model while its ontology is on: its concepts and business
// model; nil otherwise.
func (a *Automation) adoptedModel(ctx context.Context, project *cstore.Project) (*cstore.Ontology, error) {
	model, err := a.ctx.CurrentModel(ctx, project)
	if err != nil || model.Ontology == nil {
		return nil, err
	}
	if status, _ := model.Ontology.String("status"); status != "adopted" {
		return nil, nil
	}
	var adopted cstore.Ontology
	if err := deliveryrecords.DecodeJSON(jsjson.Obj("concepts", deliveryrecords.Member(model.Ontology, "concepts"),
		"businessModel", deliveryrecords.Member(model.Ontology, "businessModel")), &adopted); err != nil {
		return nil, err
	}
	return &adopted, nil
}

// ontologyState is the adopted model for the pull request's target and whether it confirms every touched
// element: the concepts whose evidence a changed file cites, with every concept related to one, are the
// relevant ones.
func (a *Automation) ontologyState(ctx context.Context, project *cstore.Project, remote *cstore.RemotePull) (ontologyState, error) {
	c := a.ctx
	model, err := c.CurrentModel(ctx, project)
	if err != nil {
		return ontologyState{}, err
	}
	var adopted *cstore.Ontology
	if model.Ontology != nil {
		if status, _ := model.Ontology.String("status"); status == "adopted" {
			adopted = &cstore.Ontology{}
			if err := deliveryrecords.DecodeJSON(model.Ontology, adopted); err != nil {
				return ontologyState{}, err
			}
		}
	}
	touched := map[string]bool{}
	if adopted != nil {
		for _, concept := range adopted.Concepts {
			if slices.ContainsFunc(concept.Evidence, func(evidence cstore.Evidence) bool {
				return slices.ContainsFunc(remote.Files, func(file cstore.DiffFile) bool { return file.Path == evidence.Path })
			}) {
				touched[concept.ID] = true
			}
		}
		for expanded := true; expanded; {
			expanded = false
			for _, relation := range adopted.Relations {
				if touched[relation.From] || touched[relation.To] {
					for _, id := range []string{relation.From, relation.To} {
						if !touched[id] {
							touched[id] = true
							expanded = true
						}
					}
				}
			}
		}
	}
	var relevant []cstore.OntologyConcept
	if adopted != nil {
		for _, concept := range adopted.Concepts {
			if touched[concept.ID] {
				relevant = append(relevant, concept)
			}
		}
	}
	reevaluating := false
	if model.Baseline != nil {
		var baseline cstore.Baseline
		if err := deliveryrecords.DecodeJSON(model.Baseline, &baseline); err != nil {
			return ontologyState{}, err
		}
		sha := baseline.SourceSHA
		if baseline.AdoptedSHA != nil {
			sha = *baseline.AdoptedSHA
		}
		reevaluation, err := requestshandler.ModelReevaluation(ctx, c.Store, project, &baseline, sha)
		if err != nil {
			return ontologyState{}, err
		}
		reevaluating = reevaluation != nil
	}
	unconfirmedConcept := slices.ContainsFunc(relevant, func(concept cstore.OntologyConcept) bool {
		return concept.Importance == cstore.ImportanceUnknown || concept.SourceVerdict == cstore.Conflicting ||
			concept.SourceVerdict == cstore.SourceVerdictUnconfirmed
	})
	unconfirmed := project.OntologyEnabled && (reevaluating || unconfirmedConcept)
	ready := false
	if adopted != nil && adopted.BusinessModel != nil {
		contexts := []string{}
		for _, concept := range relevant {
			if concept.ContextID != nil && *concept.ContextID != "" {
				contexts = append(contexts, *concept.ContextID)
			}
		}
		ready = len(workscope.UnresolvedBusinessContracts(*adopted.BusinessModel, contexts)) == 0 &&
			adopted.SourceSHA == remote.BaseSHA && len(relevant) > 0 && !unconfirmed
	}
	state := ontologyState{ready: ready, unconfirmed: unconfirmed}
	if adopted != nil {
		state.ontology = jsjson.Obj("concepts", deliveryrecords.Member(model.Ontology, "concepts"), "businessModel", deliveryrecords.Member(model.Ontology, "businessModel"))
		if ready {
			state.input = jsjson.Obj("concepts", deliveryrecords.Member(model.Ontology, "concepts"), "relations", deliveryrecords.Member(model.Ontology, "relations"),
				"turtle", deliveryrecords.Member(model.Ontology, "turtle"), "businessModel", deliveryrecords.Member(model.Ontology, "businessModel"))
		}
	}
	return state, nil
}

// activeStatus reports whether a run is still queued or under way.
func activeStatus(status cstore.RunStatus) bool {
	switch status {
	case cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingUser, cstore.AwaitingExternal:
		return true
	}
	return false
}

// task is the review or re-check for exactly this state: finished, still pending, or unable to start or
// finish. One that its request's hold stopped is pending while the hold lasts and is admitted again once it
// ends.
func (a *Automation) task(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, kind cstore.RunKind,
	fingerprint string) (taskOutcome, error) {
	c := a.ctx
	all, err := listRecords[cstore.RunsClass](ctx, c, "runs", project.ID)
	if err != nil {
		return taskOutcome{}, err
	}
	var runs []*Run
	for _, run := range all {
		task := run.Value.PullTask
		if run.Value.Kind == kind && task != nil && task.PullID == pull.Value.ID && task.Fingerprint == fingerprint {
			runs = append(runs, run)
		}
	}
	slices.SortStableFunc(runs, func(x, y *Run) int {
		switch difference := y.Value.CreatedAt - x.Value.CreatedAt; {
		case difference < 0:
			return -1
		case difference > 0:
			return 1
		}
		return 0
	})
	var latest *Run
	if len(runs) > 0 {
		latest = runs[0]
	}
	if latest != nil && latest.Value.Status == cstore.RunStatusCompleted {
		return taskOutcome{state: taskDone, run: latest}, nil
	}
	if latest != nil && activeStatus(latest.Value.Status) {
		return taskOutcome{state: taskPending, run: latest}, nil
	}
	// A review or re-check its request's hold stopped did not end: it waits for the ticket's return, then the
	// same state is reviewed or checked again.
	heldStop := latest != nil && latest.Value.Status == cstore.RunStatusCancelled && latest.Value.Stage == "held"
	if heldStop && latest.Value.RequestID != nil && *latest.Value.RequestID != "" {
		request, err := deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *latest.Value.RequestID)
		if err != nil {
			return taskOutcome{}, err
		}
		waits, err := a.tickets.WaitsForTicket(ctx, request)
		if err != nil {
			return taskOutcome{}, err
		}
		if waits {
			return taskOutcome{state: taskPending, run: latest}, nil
		}
	}
	if latest != nil && !heldStop && (latest.Value.Status == cstore.RunStatusFailed || latest.Value.Status == cstore.RunStatusCancelled ||
		latest.Value.Status == cstore.RunStatusUnknown) {
		why := latest.Value.Stage
		if latest.Value.Reason != nil {
			why = *latest.Value.Reason
		}
		reason := "새 head의 개발 검사를 마치지 못했습니다: " + why
		if kind == cstore.RunKindPullReview {
			reason = "리뷰 작업을 마치지 못했습니다: " + why
		}
		return taskOutcome{state: taskStopped, run: latest, reason: reason}, nil
	}
	remote := &pull.Value.Remote
	raw, err := a.runs.EnqueuePullTask(ctx, actor, project.ID, runshandler.PullTask{PullID: pull.Value.ID, Kind: kind,
		HeadSHA: remote.HeadSHA, BaseSHA: remote.BaseSHA, Fingerprint: fingerprint})
	if err != nil {
		switch codeOf(err) {
		case domain.BudgetExhausted:
			return taskOutcome{state: taskStopped, reason: "요청의 누적 한도가 소진되었습니다."}, nil
		case domain.Cancelled:
			return taskOutcome{state: taskStopped, reason: "요청이 취소되었습니다."}, nil
		}
		return taskOutcome{}, err
	}
	run, err := deliveryrecords.Parse[cstore.RunsClass]("runs", raw)
	if err != nil {
		return taskOutcome{}, err
	}
	if run.Value.Status == cstore.RunStatusCompleted {
		return taskOutcome{state: taskDone, run: run}, nil
	}
	return taskOutcome{state: taskPending, run: run}, nil
}

// waiting records why the pull request waits, and answers it as stored.
func (a *Automation) waiting(ctx context.Context, id, reason string) (*Pull, error) {
	if err := a.record(ctx, id, jsjson.Obj("mergeState", "not_requested", "mergeReasons", []any{reason}), "", nil); err != nil {
		return nil, err
	}
	return a.requirePull(ctx, id)
}

// record applies changes to Milo's record of the pull request. With receipt (non-empty), the tier write the
// record holds what it left of is marked recorded in the same transaction, so a record that fails after the
// provider confirmed the write leaves the receipt for settleTierWrites to read back. With rule, the record is
// of Milo's CodeCommit rule for the head written for that judgment, and whether it clears the head's voided
// mark is decided on the record as it stands in the same transaction. Merge reasons written here keep the
// reason the head has no provider enforcement and the reason no administrator may merge or land it where the
// record shows them; neither is kept on a pull request that is no longer open. A pass that changes nothing
// writes nothing.
func (a *Automation) record(ctx context.Context, id string, changes *jsjson.Object, receipt string, rule *reviewdomain.RuleBasis) error {
	c := a.ctx
	if a.recordFault != nil {
		if err := a.recordFault(ctx, changes); err != nil {
			return err
		}
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := a.requirePull(ctx, id)
		if err != nil {
			return err
		}
		next := spread(current.Object, changes)
		if rule != nil && reviewdomain.Unvoided(current.Value, *rule) {
			next.Set("voidedRuleHeadSha", nil)
		}
		open := deliveryrecords.Member(next, "remote", "state") == "open"
		_, reasonsChanged := changes.Get("mergeReasons")
		for _, kept := range []string{reviewdomain.Unenforced, reviewdomain.NoAdministrator} {
			reasons := deliveryrecords.Texts(deliveryrecords.Member(next, "mergeReasons"))
			if open && reasonsChanged && slices.Contains(current.Value.MergeReasons, kept) && !slices.Contains(reasons, kept) {
				next.Set("mergeReasons", append(slices.Clone(jsonItems(deliveryrecords.Member(next, "mergeReasons"))), kept))
			}
		}
		if open && slices.Contains(deliveryrecords.Texts(deliveryrecords.Member(next, "mergeReasons")), reviewdomain.NoAdministrator) {
			next.Set("mergeState", "blocked")
		}
		if !same(next, current.Object) {
			next.Set("updatedAt", c.Now())
			if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision); err != nil {
				return err
			}
		}
		if receipt == "" {
			return nil
		}
		operation, err := deliveryrecords.Get[cstore.Operation](ctx, c, "operations", receipt)
		if err != nil || operation == nil || operation.Value.Unrecorded == nil || !*operation.Value.Unrecorded {
			return err
		}
		_, err = deliveryrecords.Put[cstore.Operation](ctx, c, "operations", operation.Object.Clone().Set("unrecorded", false), operation.Value.Revision)
		return err
	})
}
