package automation

import (
	"context"
	"slices"
	"strings"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons Milo's merge records about a provider merge queue.
const (
	personQueue      = "사람이 켠 공급자 병합 대기가 있습니다. Milo는 이 대기를 취소하지 않으며 저장소 보호 규칙만 적용됩니다."
	queueCancelled   = "공급자 병합 대기가 취소되었습니다."
	cancelUnclear    = "공급자 병합 대기의 취소 결과를 확인해야 합니다."
	mergeReadNeeded  = "원격 병합 결과를 조회해야 합니다."
	cancelReadFirst  = "이전 병합 대기 취소의 실제 결과를 먼저 확인해야 합니다."
	requestReadFirst = "리뷰 요청 또는 승인 규칙 반영 결과를 원격 조회로 먼저 확인해야 합니다."
)

// pendingState reports whether a receipt's outcome is still unclear: sent or unknown.
func pendingState(state cstore.OperationState) bool {
	return state == cstore.OperationStateSent || state == cstore.OperationStateUnknown
}

// Merge merges a pull request in apply when every condition holds for its current head: an ordinary pull
// request with passed development checks, the current judged tier without weakening, qualified approvals for
// the tier or the repository protection's larger count, the adopted baseline, current authority, the
// connection's CI read, reviewer request and approval read and conditional merge capabilities confirmed again
// right before, external CI, provider protection, no conflict and no merge, review request or approval rule
// write of the head whose outcome is still unclear, for a request that still stands behind the change (see
// deliveryhandler.PullWorkStops) and a delivering run neither stopped nor with an unconfirmed end, checked
// again right before the merge is sent. Otherwise it records why and which state applies: a reason no wait
// resolves shows Milo cannot merge before any CI, review or integration wait, an earlier merge of the head whose
// outcome reads cannot establish shows the outcome as unclear, and a provider queue a person turned on is left
// to the provider.
func (a *Automation) Merge(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	// A merge of this pull request whose answer was lost, whatever judgment, approvals or head it was sent for,
	// is read back first, so the refresh records what it did.
	listed, err := listRecords[cstore.Operation](ctx, c, "operations", projectID)
	if err != nil {
		return nil, err
	}
	read, err := a.readBackMerges(ctx, project, id, listed)
	if err != nil {
		return nil, err
	}
	if read {
		if listed, err = listRecords[cstore.Operation](ctx, c, "operations", projectID); err != nil {
			return nil, err
		}
	}
	pull, err := a.delivery.Refresh(ctx, actor, projectID, id)
	if err != nil {
		return nil, err
	}
	// An administrator merges: the project has one, so the reason that it has none no longer applies.
	if err := a.ShowAdministered(ctx, pull.Value.ID, false); err != nil {
		return nil, err
	}
	remote := &pull.Value.Remote
	var judgment *cstore.PullTierJudgment
	if value, ok := pull.Value.TierJudgment.Get(); ok {
		judgment = &value
	}
	reasons := []string{}
	wait := cstore.Blocked
	blocked := false
	block := func(reason string) {
		reasons = append(reasons, reason)
		blocked = true
	}
	var operations []*cstore.Operation
	for _, operation := range listed {
		if operation.Value.TargetID == id && pendingState(operation.Value.State) {
			operations = append(operations, operation.Value)
		}
	}
	if slices.ContainsFunc(operations, func(operation *cstore.Operation) bool { return operation.Kind == cstore.CancelMerge }) {
		reasons = append(reasons, cancelReadFirst)
	}
	// One that the read could not establish keeps every other merge of the head from being sent, also one for
	// another judgment or set of approvers: no merge is sent while an earlier one may still land.
	head := remote.HeadSHA
	unclear := slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		return reviewhandler.UnclearMerge(operation, id, &head)
	})
	if unclear {
		reasons = append(reasons, reviewdomain.MergeUnclear)
	}
	// A review request or approval rule write for this head whose answer was lost is read back first.
	if slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		return operation.Kind == cstore.OperationKindReviewRequest &&
			strings.HasPrefix(operation.Key, deliveryhandler.HeadKeyPrefix(id, head))
	}) {
		reasons = append(reasons, requestReadFirst)
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	if project.Status != cstore.ProjectStatusActive {
		block("프로젝트가 실행 가능 상태가 아닙니다.")
	}
	if reviewtier.ReviewMode(project) != cstore.Apply {
		block("처리 모드가 적용이 아닙니다.")
	}
	current := false
	if judgment != nil {
		if current, err = a.IsCurrent(ctx, pull); err != nil {
			return nil, err
		}
	}
	if !current || judgment.Status != cstore.Judged {
		block("현재 변경에 대한 리뷰 등급 판정이 필요합니다.")
	}
	if judgment != nil && judgment.Weakening.Weakens {
		block("약화 변경은 Milo가 병합하지 않으며 사람이 직접 병합해야 합니다.")
	}
	if remote.Draft || !pull.Value.DevelopmentPassed || pull.Value.TestedHeadSHA == nil || *pull.Value.TestedHeadSHA != head {
		block("일반 PR과 현재 head의 개발 검사 통과가 필요합니다.")
	}
	if !domain.ExternalChecksPassed(profile.RequiredCi, remote) {
		reasons = append(reasons, "현재 통합 변경의 필수 외부 CI가 통과하지 않았습니다.")
		if slices.ContainsFunc(remote.Checks, func(check cstore.CiCheck) bool { return check.Status == cstore.CiCheckStatusPending }) {
			wait = cstore.CiWaiting
		}
	}
	if upToDate, ok := remote.UpToDate.Get(); ok && !upToDate {
		reasons = append(reasons, "대상 브랜치를 통합해야 합니다. 통합한 head는 개발 검사·리뷰·승인을 다시 받습니다.")
		wait = cstore.IntegrationNeeded
	}
	if remote.ApprovalsSatisfied == nil || !*remote.ApprovalsSatisfied || remote.ProtectionSatisfied == nil ||
		!*remote.ProtectionSatisfied || remote.Conflict == nil || *remote.Conflict {
		reasons = append(reasons, "저장소 승인·보호 조건·충돌 상태를 확인해야 합니다.")
	}
	run, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return nil, err
	}
	if domain.BootstrapChange(run.Value.Kind, run.Value.Profile.Checks) {
		block(reviewdomain.BootstrapUntiered)
	}
	canary, err := a.canaryWork(ctx, run.Value)
	if err != nil {
		return nil, err
	}
	if canary {
		block(reviewdomain.CanaryUnmerged)
	}
	if !reviewdomain.BusinessVerificationPassed(jsjson.MustStringify(run.Object)) {
		block("같은 변경의 업무 경계·규칙·인계와 필수 시나리오 검증을 확인해야 합니다.")
	}
	if deliveryhandler.StoppedOrUnconfirmed(run.Value) {
		block("실행이 중단되었거나 종료 결과가 불명확합니다.")
	}
	// The request must still stand behind the change, here and again right before the merge is sent.
	stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, a.tickets, run.Value, false)
	if err != nil {
		return nil, err
	}
	for _, stop := range stops {
		block(reviewhandler.MergeStopped[stop])
	}
	// A protection count the provider cannot state is unconfirmed, never zero.
	if remote.RequiredApprovals.Present && remote.RequiredApprovals.Null {
		block("저장소 보호 규칙의 필요 승인 수를 확인하지 못했습니다.")
	}
	if judgment != nil && current && judgment.Status == cstore.Judged && !tierProtected(project, judgment, remote) {
		block(reviewdomain.TierUnprotected)
	}
	var approvals *cstore.ApprovalCount
	required := 0.0
	if judgment != nil {
		required = approval.Required(judgment, remote)
	}
	if judgment != nil && current && judgment.Status == cstore.Judged {
		if approvals, err = a.count(ctx, project, pull.Value, required); err != nil {
			return nil, err
		}
		reasons = append(reasons, approvals.Reasons...)
		// An unattributed human commit or a rule that is not Milo's waits for a person, not for reviews.
		if len(approvals.Unattributed) > 0 || slices.Contains(approvals.Reasons, reviewdomain.RuleDiffers) {
			blocked = true
		}
		if float64(len(approvals.Eligible)) < required {
			wait = cstore.ReviewerShortage
		} else if float64(len(approvals.Approvers)) < required {
			reasons = append(reasons, "자격 승인 "+jsjson.FormatNumber(float64(len(approvals.Approvers)))+"건으로 필요 승인 "+
				jsjson.FormatNumber(required)+"건이 모이지 않았습니다.")
			if wait == cstore.Blocked {
				wait = cstore.ReviewWaiting
			}
		}
	}
	var baseline *cstore.Baseline
	if project.BaselineID != nil && *project.BaselineID != "" {
		if baseline, err = get[cstore.Baseline](ctx, c, "baselines", *project.BaselineID); err != nil {
			return nil, err
		}
	}
	if baseline == nil || baseline.Status != cstore.BaselineStatusAdopted || baseline.AdoptedSHA == nil || *baseline.AdoptedSHA != remote.BaseSHA {
		block("현재 대상 커밋의 채택 기준선이 필요합니다.")
	}
	// The capabilities apply mode needs, and a CodeCommit project's active reviewer, are read again right
	// before every merge; the mode stays meanwhile.
	probe, err := c.CurrentSource(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	halted, err := a.applyHalted(ctx, project, &probe.Capabilities, false)
	if err != nil {
		return nil, err
	}
	if halted != "" {
		block(halted)
	}
	unenforced, err := a.unenforced(ctx, project, pull.Value)
	if err != nil {
		return nil, err
	}
	if unenforced != "" {
		block(unenforced)
	}
	if probe.BranchSHA != remote.BaseSHA || remote.BaseBranch != project.Connection.Branch {
		block("현재 대상의 기준이 달라졌습니다.")
	}
	var approvalsValue any
	if approvals != nil {
		approvalsValue = approvalObject(approvals)
	}
	if len(reasons) > 0 {
		// A queue a person turned on is theirs: Milo neither cancels it nor shows it as Milo's unclear outcome.
		personQueued := false
		if remote.MergeQueued {
			milo, err := a.queuedByMilo(ctx, projectID, id)
			if err != nil {
				return nil, err
			}
			personQueued = !milo
		}
		if personQueued {
			reasons = append(reasons, personQueue)
		} else if remote.MergeQueued {
			if err := a.CancelQueued(ctx, actor, projectID, id); err != nil {
				return nil, err
			}
		}
		state := wait
		switch {
		case remote.State == cstore.RemotePullStateMerged:
			state = cstore.PullMergeStateMerged
		case personQueued:
			state = cstore.PullMergeStateQueued
		case unclear:
			state = cstore.PullMergeStateUnknown
		case blocked:
			state = cstore.Blocked
		}
		shown := reasons
		if state == cstore.PullMergeStateMerged {
			shown = []string{}
		}
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
			if err != nil {
				return err
			}
			next := spread(latest.Object, jsjson.Obj("mergeState", string(state), "mergeReasons", deliveryrecords.StringValues(shown),
				"approvals", approvalsValue))
			if same(next, latest.Object) {
				return nil
			}
			if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next.Set("updatedAt", c.Now()), latest.Value.Revision); err != nil {
				return err
			}
			return c.Store.Audit(ctx, projectID, actor.ID, "merge.blocked", id, c.Now())
		})
		if err != nil {
			return nil, err
		}
		return deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	fingerprint := hash(jsjson.Obj("judgment", judgment.Fingerprint, "approvers", deliveryrecords.StringValues(approvals.Approvers),
		"tier", string(judgment.Tier), "required", required))
	// The key names the head, so a merge of the head whose outcome is unclear is found whatever it rested on.
	key := deliveryhandler.HeadKeyPrefix(id, head) + fingerprint
	reconcile := a.mergeOutcome(project, credential, remote.RemoteID)
	tier := judgment.Tier
	recorded, err := func() (*Pull, error) {
		observed, err := projectshandler.Perform(ctx, a.actions, projectshandler.Write[*cstore.RemotePull]{
			Actor:       actor,
			ProjectID:   projectID,
			Kind:        cstore.Merge,
			Key:         key,
			TargetID:    id,
			Fingerprint: fingerprint,
			Guard: func(ctx context.Context) error {
				latest, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
				if err != nil {
					return err
				}
				if err := c.Active(latest); err != nil {
					return err
				}
				if err := check(reviewtier.ReviewMode(latest) == cstore.Apply, domain.Conflict); err != nil {
					return err
				}
				halted, err := a.applyHalted(ctx, latest, nil, false)
				if err != nil {
					return err
				}
				if err := check(halted == "", domain.Conflict); err != nil {
					return err
				}
				stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
				if err != nil {
					return err
				}
				currentNow, err := a.IsCurrent(ctx, stored)
				if err != nil {
					return err
				}
				if err := check(currentNow, domain.Conflict); err != nil {
					return err
				}
				// A person's raise or withdrawn raise keeps the judgment's fingerprint, so the tier and the
				// approval count this merge was checked against are compared as well: a changed one sends nothing.
				if err := check(a.mergesOn(stored.Value, tier, required), domain.Conflict); err != nil {
					return err
				}
				// So is the provider's own count, which a read since then may have recorded below the tier's.
				if standing, ok := stored.Value.TierJudgment.Get(); ok {
					counted := stored.Value.Remote.RequiredApprovals
					if err := check(!(counted.Present && counted.Null) && tierProtected(latest, &standing, &stored.Value.Remote),
						domain.Conflict); err != nil {
						return err
					}
				}
				delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", run.Value.ID)
				if err != nil {
					return err
				}
				if err := check(!delivered.CancelRequested, domain.Cancelled); err != nil {
					return err
				}
				// A run whose end became unconfirmed since the final check sends nothing.
				if err := check(!deliveryhandler.StoppedOrUnconfirmed(delivered), domain.Conflict); err != nil {
					return err
				}
				// Neither does another merge of the head admitted since then whose outcome is still unclear.
				all, err := listValues[cstore.Operation](ctx, c, "operations", projectID)
				if err != nil {
					return err
				}
				if err := check(!slices.ContainsFunc(all, func(operation *cstore.Operation) bool {
					return operation.Key != key && reviewhandler.UnclearMerge(operation, id, &head)
				}), domain.Conflict); err != nil {
					return err
				}
				// A re-analysis, a split, a hold or a confirmation committed since the final check sends nothing.
				stops, err := deliveryhandler.PullWorkStops(ctx, c.Store, a.tickets, delivered, false)
				if err != nil {
					return err
				}
				if err := check(!slices.Contains(stops, deliveryhandler.StopCancelled), domain.Cancelled); err != nil {
					return err
				}
				if err := check(len(stops) == 0, domain.Conflict); err != nil {
					return err
				}
				if stored.Value.MergeOperationKey == nil || *stored.Value.MergeOperationKey != key {
					next := stored.Object.Clone().Set("mergeOperationKey", key).Set("updatedAt", c.Now())
					if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, stored.Value.Revision); err != nil {
						return err
					}
				}
				return nil
			},
			Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (*cstore.RemotePull, error) {
				// Approvals are counted again right before sending; a withdrawn approval stops the merge.
				latest, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", id)
				if err != nil {
					return nil, err
				}
				recount, err := a.count(ctx, project, latest, required)
				if err != nil {
					return nil, err
				}
				if err := check(float64(len(recount.Approvers)) >= required && len(recount.Unattributed) == 0 &&
					len(recount.Reasons) == 0, domain.Conflict); err != nil {
					return nil, err
				}
				if err := c.Source.Merge(ctx, project.Connection, credential, remote, profile.RequiredCi, sourceport.Authorize(authorize)); err != nil {
					return nil, err
				}
				observed, found, err := reconcile(ctx)
				if err != nil {
					return nil, err
				}
				if !found {
					return nil, fail(domain.OutcomeUnknown)
				}
				return observed, nil
			},
			Reconcile: reconcile,
			Result:    func(remote *cstore.RemotePull) any { return deliveryrecords.JSONValue(remote) },
		})
		if err != nil {
			return nil, err
		}
		// A merge a concurrent refresh already recorded is counted there; its follow-up may repeat here.
		observedMerge := false
		var recorded *Pull
		err = c.Store.Atomic(ctx, func(ctx context.Context) error {
			latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
			if err != nil {
				return err
			}
			merged := observed.State == cstore.RemotePullStateMerged
			observedMerge = merged && latest.Value.Remote.State != cstore.RemotePullStateMerged
			state := cstore.PullMergeStateQueued
			if merged {
				state = cstore.PullMergeStateMerged
			}
			next := spread(latest.Object, jsjson.Obj("remote", deliveryrecords.JSONValue(observed), "approvals", approvalsValue,
				"mergeState", string(state), "mergeReasons", []any{}, "updatedAt", c.Now()))
			recorded, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, latest.Value.Revision)
			return err
		})
		if err != nil {
			return nil, err
		}
		if observed.State == cstore.RemotePullStateMerged {
			a.delivery.Merged(ctx, recorded, observedMerge)
		}
		return recorded, nil
	}()
	if err == nil {
		return recorded, nil
	}
	code := codeOf(err)
	state, reason := cstore.PullMergeStateUnknown, mergeReadNeeded
	if code != "" {
		reason = code.Message()
		if code != domain.OutcomeUnknown {
			state = cstore.Blocked
		}
	}
	if recordErr := c.Store.Atomic(ctx, func(ctx context.Context) error {
		latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
		if err != nil {
			return err
		}
		next := spread(latest.Object, jsjson.Obj("mergeState", string(state), "mergeReasons", []any{reason}, "updatedAt", c.Now()))
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, latest.Value.Revision)
		return err
	}); recordErr != nil {
		return nil, recordErr
	}
	if code != "" {
		return nil, err
	}
	return nil, fail(domain.OutcomeUnknown)
}

// mergesOn reports whether the stored judgment of pull is still the judged tier that requires required
// qualified approvals, as Milo's merge checked it: a tier a person raised or lowered since, or a repository
// protection count recorded since, makes the merge's final check stale.
func (a *Automation) mergesOn(pull *cstore.PullsClass, tier cstore.PullTierLabel, required float64) bool {
	judgment, ok := pull.TierJudgment.Get()
	return ok && judgment.Status == cstore.Judged && judgment.Tier == tier && approval.Required(&judgment, &pull.Remote) == required
}

// tierProtected reports whether the provider itself refuses a merge of remote below the approvals the judged tier
// needs. Only the provider can stop the merge of an approval withdrawn after Milo counted it last, so Milo merges
// nothing its protection asks fewer approvals of than the tier does. A CodeCommit pull request carries Milo's own
// approval rule for the tier, checked with the approvals; a count the provider could not read blocks by itself.
func tierProtected(project *cstore.Project, judgment *cstore.PullTierJudgment, remote *cstore.RemotePull) bool {
	if project.Connection.Provider == cstore.Codecommit {
		return true
	}
	protection, known := remote.RequiredApprovals.Get()
	return !known || protection >= judgment.RequiredApprovals
}

// readBackMerges reads every merge of the pull request id whose outcome is unclear back by its receipt alone,
// sending nothing: a read that shows the pull request merged or queued confirms it, and one that shows neither,
// or fails, leaves it unclear. It answers whether there was any.
func (a *Automation) readBackMerges(ctx context.Context, project *cstore.Project, id string, operations []*Operation) (bool, error) {
	var unclear []*cstore.Operation
	for _, operation := range operations {
		if reviewhandler.UnclearMerge(operation.Value, id, nil) {
			unclear = append(unclear, operation.Value)
		}
	}
	if len(unclear) == 0 {
		return false, nil
	}
	pull, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, a.ctx, "pulls", id)
	if err != nil {
		return false, err
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return false, err
	}
	// One read of the pull request answers for every unclear merge of it.
	outcome := a.mergeOutcome(project, credential, pull.Remote.RemoteID)
	var (
		done   bool
		answer *cstore.RemotePull
		found  bool
		failed error
	)
	read := func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		if !done {
			done = true
			answer, found, failed = outcome(ctx)
		}
		return answer, found, failed
	}
	for _, operation := range unclear {
		_, _, _ = projectshandler.ReadBack(ctx, a.actions, operation.ID, read, func(remote *cstore.RemotePull) any { return deliveryrecords.JSONValue(remote) })
	}
	return true, nil
}

// mergeOutcome reads the pull request back: merged or queued answers the merge Milo sent; anything else,
// nothing.
func (a *Automation) mergeOutcome(project *cstore.Project, credential sourceport.Credential, remoteID string) func(ctx context.Context) (*cstore.RemotePull, bool, error) {
	return func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		remote, err := a.ctx.Source.Pull(ctx, target(project), credential, remoteID)
		if err != nil {
			return nil, false, err
		}
		if remote.State == cstore.RemotePullStateMerged || remote.MergeQueued {
			return remote, true, nil
		}
		return nil, false, nil
	}
}

// receiptResult is a confirmed receipt's result as JSON.parse reads it, and false when it is no JSON.
func receiptResult(result string) (any, bool) {
	value, err := jsjson.Parse(result)
	return value, err == nil
}

// queuedByMilo reports whether Milo's own merge admission may have put the pull request in the provider's
// queue: a merge whose transmission started and whose outcome is unclear, or whose confirmed outcome was a
// queued merge.
func (a *Automation) queuedByMilo(ctx context.Context, projectID, id string) (bool, error) {
	operations, err := listValues[cstore.Operation](ctx, a.ctx, "operations", projectID)
	if err != nil {
		return false, err
	}
	return slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		if operation.Kind != cstore.Merge || operation.TargetID != id || !operation.TransmissionStarted {
			return false
		}
		if pendingState(operation.State) {
			return true
		}
		if operation.State != cstore.OperationStateConfirmed || operation.Result == nil || *operation.Result == "" {
			return false
		}
		value, ok := receiptResult(*operation.Result)
		// A result that is no JSON, or null (whose member read throws), may be a queue Milo started.
		if !ok || value == nil {
			return true
		}
		return deliveryrecords.Member(value, "mergeQueued") == true
	}), nil
}

// CancelQueued cancels the provider queue Milo's merge put the pull request in and records the observed
// result. A queue a person turned on is left alone: Milo has no receipt for it and never cancels it.
func (a *Automation) CancelQueued(ctx context.Context, actor *cstore.User, projectID, id string) error {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return err
	}
	pull, err := a.delivery.Refresh(ctx, actor, projectID, id)
	if err != nil {
		return err
	}
	if err := check(pull.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return err
	}
	operations, err := listValues[cstore.Operation](ctx, c, "operations", projectID)
	if err != nil {
		return err
	}
	var pending *cstore.Operation
	for _, operation := range operations {
		if operation.Kind == cstore.CancelMerge && operation.TargetID == id && pendingState(operation.State) {
			pending = operation
			break
		}
	}
	if !pull.Value.Remote.MergeQueued && pending == nil {
		return nil
	}
	if pending == nil {
		milo, err := a.queuedByMilo(ctx, projectID, id)
		if err != nil || !milo {
			return err
		}
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	all, err := listValues[cstore.Operation](ctx, c, "operations", projectID)
	if err != nil {
		return err
	}
	var admissions []*cstore.Operation
	for _, operation := range all {
		if operation.Kind == cstore.Merge && operation.TargetID == id && operation.TransmissionStarted {
			admissions = append(admissions, operation)
		}
	}
	mergeKey := pull.Value.MergeOperationKey
	if mergeKey == nil && len(admissions) == 1 {
		mergeKey = &admissions[0].Key
	}
	// Cancellation belongs to one durable merge admission, even when head/base and project settings repeat.
	var fingerprint, key string
	if pending != nil {
		fingerprint, key = pending.Fingerprint, pending.Key
	} else {
		fingerprint = hash(jsjson.Obj("pull", id, "mergeKey", nullText(mergeKey)))
		key = id + ":" + fingerprint
	}
	remote := &pull.Value.Remote
	reconcile := func(ctx context.Context) (*cstore.RemotePull, bool, error) {
		observed, err := c.Source.Pull(ctx, target(project), credential, remote.RemoteID)
		if err != nil {
			return nil, false, err
		}
		if observed.State == cstore.RemotePullStateMerged || !observed.MergeQueued {
			return observed, true, nil
		}
		return nil, false, nil
	}
	err = func() error {
		if err := check(pending != nil || mergeKey != nil, domain.OutcomeUnknown); err != nil {
			return err
		}
		observed, err := projectshandler.Perform(ctx, a.actions, projectshandler.Write[*cstore.RemotePull]{
			Actor:       actor,
			ProjectID:   projectID,
			Kind:        cstore.CancelMerge,
			TargetID:    id,
			Key:         key,
			Fingerprint: fingerprint,
			Guard: func(ctx context.Context) error {
				_, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
				return err
			},
			Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (*cstore.RemotePull, error) {
				if err := c.Source.CancelMerge(ctx, project.Connection, credential, remote, sourceport.Authorize(authorize)); err != nil {
					return nil, err
				}
				observed, found, err := reconcile(ctx)
				if err != nil {
					return nil, err
				}
				if !found {
					return nil, fail(domain.OutcomeUnknown)
				}
				return observed, nil
			},
			Reconcile: reconcile,
			Result:    func(remote *cstore.RemotePull) any { return deliveryrecords.JSONValue(remote) },
		})
		if err != nil {
			return err
		}
		observedMerge := false
		var recorded *Pull
		err = c.Store.Atomic(ctx, func(ctx context.Context) error {
			current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
			if err != nil {
				return err
			}
			merged := observed.State == cstore.RemotePullStateMerged
			observedMerge = merged && current.Value.Remote.State != cstore.RemotePullStateMerged
			state, reasons := cstore.Blocked, []any{queueCancelled}
			if merged {
				state, reasons = cstore.PullMergeStateMerged, []any{}
			}
			next := spread(current.Object, jsjson.Obj("remote", deliveryrecords.JSONValue(observed), "mergeState", string(state),
				"mergeReasons", reasons, "updatedAt", c.Now()))
			recorded, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision)
			return err
		})
		if err != nil {
			return err
		}
		// The provider merged before the cancellation took effect: the merge is followed like any other.
		if observedMerge {
			a.delivery.Merged(ctx, recorded, true)
		}
		return nil
	}()
	if err == nil {
		return nil
	}
	if recordErr := a.markCancelUnclear(ctx, id); recordErr != nil {
		return recordErr
	}
	return err
}

// markCancelUnclear records on a pull request that is not merged that the outcome of a cancellation of its
// provider queue must be read back.
func (a *Automation) markCancelUnclear(ctx context.Context, id string) error {
	c := a.ctx
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", id)
		if err != nil || current.Value.Remote.State == cstore.RemotePullStateMerged {
			return err
		}
		next := spread(current.Object, jsjson.Obj("mergeState", string(cstore.PullMergeStateUnknown),
			"mergeReasons", []any{cancelUnclear}, "updatedAt", c.Now()))
		_, err = deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, current.Value.Revision)
		return err
	})
}

// StopQueued withdraws the provider merge queue Milo started for each open pull request of the project — those
// in only, when it is not nil — reading back what the provider did with it (see CancelQueued); a cancellation
// that fails is recorded as unclear on its pull request, and the next call tries it again.
func (a *Automation) StopQueued(ctx context.Context, actor *cstore.User, projectID string, only map[string]bool) error {
	c := a.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return err
	}
	operations, err := listValues[cstore.Operation](ctx, c, "operations", projectID)
	if err != nil {
		return err
	}
	admitted := map[string]bool{}
	for _, operation := range operations {
		if operation.Kind == cstore.Merge && operation.TransmissionStarted {
			admitted[operation.TargetID] = true
		}
	}
	pulls, err := listValues[cstore.PullsClass](ctx, c, "pulls", projectID)
	if err != nil {
		return err
	}
	for _, pull := range pulls {
		if pull.Remote.State != cstore.Open || !admitted[pull.ID] || (only != nil && !only[pull.ID]) {
			continue
		}
		if err := a.CancelQueued(ctx, actor, projectID, pull.ID); err != nil {
			if err := a.markCancelUnclear(ctx, pull.ID); err != nil {
				return err
			}
		}
	}
	return nil
}

// RecordMerge records who merged a pull request Milo observed merged: Milo when its own merge admission was
// sent, a person otherwise. A person's merge is recorded with the qualified approvals of the merged head counted
// against what its current judgment required, so a merge before the tier's approvals stays visible as such; an
// unreadable count is recorded as unknown. Recorded once.
func (a *Automation) RecordMerge(ctx context.Context, pull *Pull) error {
	c := a.ctx
	latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
	if err != nil {
		return err
	}
	if _, merged := latest.Value.MergedBy.Get(); latest.Value.Remote.State != cstore.RemotePullStateMerged || merged {
		return nil
	}
	all, err := listValues[cstore.Operation](ctx, c, "operations", latest.Value.ProjectID)
	if err != nil {
		return err
	}
	var operations []*cstore.Operation
	for _, operation := range all {
		if operation.TargetID == latest.Value.ID {
			operations = append(operations, operation)
		}
	}
	cancelled := slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		return operation.Kind == cstore.CancelMerge && operation.State == cstore.OperationStateConfirmed
	})
	// Milo merged when one of its sent merges may have landed: an unclear one, one confirmed merged, or one
	// confirmed queued whose queue Milo never cancelled. One an administrator settled as not applied did not.
	milo := slices.ContainsFunc(operations, func(operation *cstore.Operation) bool {
		if operation.Kind != cstore.Merge || !operation.TransmissionStarted || !projectshandler.MayHaveApplied(operation) {
			return false
		}
		if operation.State != cstore.OperationStateConfirmed {
			return true
		}
		text := "null"
		if operation.Result != nil {
			text = *operation.Result
		}
		value, ok := receiptResult(text)
		if !ok {
			return true
		}
		return deliveryrecords.Member(value, "state") == "merged" || (deliveryrecords.Member(value, "mergeQueued") == true && !cancelled)
	})
	remote := &latest.Value.Remote
	var judgment *cstore.PullTierJudgment
	if value, ok := latest.Value.TierJudgment.Get(); ok && value.Status == cstore.Judged && value.HeadSHA == remote.HeadSHA {
		judgment = &value
	}
	var required, approved any
	if judgment != nil {
		count := approval.Required(judgment, remote)
		required = count
		if milo {
			if counted, ok := latest.Value.Approvals.Get(); ok && counted.HeadSHA == remote.HeadSHA {
				approved = float64(len(counted.Approvers))
			}
		} else {
			// An unreadable review state is recorded as an unknown count; the merge itself is a fact.
			if project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", latest.Value.ProjectID); err == nil {
				if counted, err := a.count(ctx, project, latest.Value, count); err == nil {
					approved = float64(len(counted.Approvers))
				}
			}
		}
	}
	by := cstore.Person
	if milo {
		by = cstore.Milo
	}
	return a.record(ctx, latest.Value.ID, jsjson.Obj("mergedBy", jsjson.Obj("by", string(by), "required", required,
		"approved", approved)), "", nil)
}

// canaryWork reports whether a run is work of the factory canary: its request, or the request it was split or
// discovered from, is a canary request. Milo never merges such a pull request.
func (a *Automation) canaryWork(ctx context.Context, run *cstore.RunsClass) (bool, error) {
	if run.RequestID == nil || *run.RequestID == "" {
		return false, nil
	}
	request, err := get[cstore.WorkRequest](ctx, a.ctx, "requests", *run.RequestID)
	if err != nil || request == nil {
		return false, err
	}
	if request.Canary != nil {
		return true, nil
	}
	parent, ok := request.ParentID.Get()
	if !ok || parent == "" {
		return false, nil
	}
	origin, err := get[cstore.WorkRequest](ctx, a.ctx, "requests", parent)
	return err == nil && origin != nil && origin.Canary != nil, err
}
