package automation

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// weakeningNotMerged is why Milo never merges a weakening change.
const weakeningNotMerged = "약화 변경은 Milo가 병합하지 않으며 사람이 직접 병합해야 합니다."

// capabilitiesUnread is why Milo sends no review request when the connection's capabilities could not be read
// again and the recorded ones halt nothing.
const capabilitiesUnread = "연결 능력을 다시 확인하지 못해 Milo가 리뷰 요청을 보내지 않습니다."

// providerIdentities are the identities of what Milo's confirmed reviewer requests leave on the provider.
func providerIdentities(pull *cstore.PullsClass) []string {
	if review, ok := pull.ProviderReview.Get(); ok {
		return review.Identities
	}
	return nil
}

// anyActive reports whether a project reviewer is active.
func anyActive(known []*cstore.ProjectReviewer) bool {
	return slices.ContainsFunc(known, func(reviewer *cstore.ProjectReviewer) bool {
		return reviewer.Status == cstore.ProjectReviewerStatusActive
	})
}

func (a *Automation) reviewers(ctx context.Context, projectID string) ([]*cstore.ProjectReviewer, error) {
	return listValues[cstore.ProjectReviewer](ctx, a.ctx, "reviewers", projectID)
}

// project is the stored project, or the given one.
func (a *Automation) projectOr(ctx context.Context, project *cstore.Project, id string) (*cstore.Project, error) {
	if project != nil {
		return project, nil
	}
	return deliveryrecords.RequireValue[cstore.Project](ctx, a.ctx, "projects", id)
}

// runOr is the stored run, or the given one.
func (a *Automation) runOr(ctx context.Context, run *cstore.RunsClass, id string) (*cstore.RunsClass, error) {
	if run != nil {
		return run, nil
	}
	return deliveryrecords.RequireValue[cstore.RunsClass](ctx, a.ctx, "runs", id)
}

func requestedRun(run *cstore.RunsClass) bool {
	return run.Kind == cstore.RunKindChange && run.RequestID != nil && *run.RequestID != ""
}

func isJudged(pull *cstore.PullsClass) (*cstore.PullTierJudgment, bool) {
	judgment, ok := pull.TierJudgment.Get()
	if !ok {
		return nil, false
	}
	return &judgment, judgment.Status == cstore.Judged
}

func nullableIs(value cstore.Nullable[string], want string) bool {
	got, ok := value.Get()
	return ok && got == want
}

// Request requests review in apply for the approvals a judged pull request needs (its tier's count, or the
// repository protection's larger one) from every qualified reviewer: neither the requester nor an author of a
// human commit. Fewer qualified reviewers than required waits as a shortage, and Milo never merges a weakening
// change. On CodeCommit the approval rule follows the current required count and qualified reviewers in each of
// these cases; without a qualified reviewer Milo's earlier rule stays as it is, and with no earlier rule either
// the project's reviewers get a rule needing more approvals than they number. On GitHub Milo's earlier requests
// of people who no longer qualify are withdrawn.
func (a *Automation) Request(ctx context.Context, actor *cstore.User, pull *Pull) error {
	project, err := a.ctx.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	// Only apply requests review; a request an earlier mode left is withdrawn.
	if reviewtier.ReviewMode(project) != cstore.Apply {
		return a.withdrawReview(ctx, actor, project, pull)
	}
	judgment, judged := isJudged(pull.Value)
	if !judged {
		return nil
	}
	codecommit := project.Connection.Provider == cstore.Codecommit
	required := approval.Required(judgment, &pull.Value.Remote)
	basis := judgmentBasis(judgment)
	if required == 0 {
		// A low tier needs no approval, but an approval rule Milo set for an earlier state would still block it.
		if codecommit {
			return a.clearApprovalRule(ctx, actor, project, pull, judgment)
		}
		if len(providerIdentities(pull.Value)) > 0 {
			count, err := a.count(ctx, project, pull.Value, 0)
			if err != nil {
				return err
			}
			return a.retract(ctx, actor, project, pull, count.Eligible)
		}
		return nil
	}
	count, err := a.count(ctx, project, pull.Value, required)
	if err != nil {
		return err
	}
	known, err := a.reviewers(ctx, project.ID)
	if err != nil {
		return err
	}
	reviewers := []reviewerName{}
	for _, reviewer := range known {
		if reviewer.Status == cstore.ProjectReviewerStatusActive && slices.Contains(count.Eligible, reviewer.Identity) {
			reviewers = append(reviewers, reviewerName{Identity: reviewer.Identity, DisplayName: reviewer.DisplayName})
		}
	}
	weakens := judgment.Weakening.Weakens
	short := float64(len(count.Eligible)) < required
	if !weakens && !short {
		if _, err := a.requestReviewers(ctx, actor, project, pull, basis, required, reviewers,
			jsjson.Obj("approvals", approvalObject(count))); err != nil {
			return err
		}
		if !codecommit {
			latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", pull.Value.ID)
			if err != nil {
				return err
			}
			return a.retract(ctx, actor, project, latest, count.Eligible)
		}
		return nil
	}
	// GitHub needs no request while Milo waits or never merges; CodeCommit's rule is the only enforcement.
	// While nobody qualifies, Milo's earlier rule stays as it is; without one, the project's reviewers get a
	// rule they cannot meet, which asks nobody.
	var enforced *holdRuleResult
	enforcedBasis := basis
	if codecommit {
		if len(reviewers) > 0 {
			enforced = &holdRuleResult{required: required, reviewers: reviewers}
		} else if len(providerIdentities(pull.Value)) == 0 {
			rule := a.unqualifiedRule(pull.Value, known, required)
			enforced = &rule
			announce := false
			enforcedBasis.Announce = &announce
		}
	}
	ruled := enforced != nil && len(enforced.reviewers) > 0
	if ruled {
		sent, err := a.requestReviewers(ctx, actor, project, pull, enforcedBasis, enforced.required, enforced.reviewers, nil)
		if err != nil || !sent {
			return err
		}
	} else if !codecommit {
		if err := a.retract(ctx, actor, project, pull, count.Eligible); err != nil {
			return err
		}
	}
	if weakens {
		return a.showWait(ctx, pull.Value.ID, cstore.Blocked, []string{weakeningNotMerged}, nil)
	}
	counted := count
	if ruled {
		latest, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, a.ctx, "pulls", pull.Value.ID)
		if err != nil {
			return err
		}
		if counted, err = a.count(ctx, project, latest, required); err != nil {
			return err
		}
	}
	return a.showWait(ctx, pull.Value.ID, cstore.ReviewerShortage, counted.Reasons, counted)
}

// Unheld reports whether the current head of the pull request lacks the hold Milo keeps on CodeCommit in apply
// (see holdUnjudged): an open pull request a request's change delivered, in an active project, whose head has
// no judgment that stands and carries no hold of Milo's, while a hold can be written. Only a stopped review
// keeps the judged rule of the head it stopped on. A high-count rule Milo recorded for the head holds it while
// its pool is the one a hold names now. project and delivered nil read the stored ones.
func (a *Automation) Unheld(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error) {
	value := pull.Value
	owner, err := a.projectOr(ctx, project, value.ProjectID)
	if err != nil {
		return false, err
	}
	if !reviewtier.AppliesOnCodeCommit(owner) {
		return false, nil
	}
	run, err := a.runOr(ctx, delivered, value.RunID)
	if err != nil {
		return false, err
	}
	if owner.Status != cstore.ProjectStatusActive || !requestedRun(run) {
		return false, nil
	}
	// A bootstrap pull request takes no tier, so nothing would release a hold; people merge it as it is.
	if domain.BootstrapChange(run.Kind, run.Profile.Checks) || value.Remote.State != cstore.Open {
		return false, nil
	}
	judgment, judged := isJudged(value)
	if judged {
		current, err := a.IsCurrent(ctx, pull)
		if err != nil {
			return false, err
		}
		if current {
			return false, nil
		}
	}
	head := value.Remote.HeadSHA
	stopped := judgment != nil && judgment.Status == cstore.Stopped && judgment.HeadSHA == head
	request, requested := value.ReviewRequest.Get()
	ruled := (requested && request.HeadSHA == head) || nullableIs(value.RuleFreeHeadSHA, head)
	if stopped && ruled {
		return false, nil
	}
	known, err := a.reviewers(ctx, owner.ID)
	if err != nil {
		return false, err
	}
	if requested && request.HeadSHA == head && request.Tier == cstore.PullTierLabelHigh && !nullableIs(value.VoidedRuleHeadSHA, head) {
		hold, err := a.holdRule(ctx, owner, value, known)
		if err != nil {
			return false, err
		}
		pool := make([]string, len(hold.reviewers))
		for i, reviewer := range hold.reviewers {
			pool[i] = reviewer.Identity
		}
		// A pool nobody is left in has no hold to write; the rule in place stays.
		return len(pool) > 0 && !reviewdomain.SameSet(pool, request.Identities), nil
	}
	if len(providerIdentities(value)) > 0 {
		return true, nil
	}
	return anyActive(known), nil
}

// Unruled reports whether the current head of the pull request, judged for exactly its current inputs, lacks the
// CodeCommit rule that judgment sets in apply while that rule would be written (see Request). Like Unheld, only
// an open pull request a request's change delivered, in an active CodeCommit project in apply, has such a head;
// project and delivered nil read the stored ones.
func (a *Automation) Unruled(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error) {
	value := pull.Value
	owner, err := a.projectOr(ctx, project, value.ProjectID)
	if err != nil {
		return false, err
	}
	if !reviewtier.AppliesOnCodeCommit(owner) {
		return false, nil
	}
	run, err := a.runOr(ctx, delivered, value.RunID)
	if err != nil {
		return false, err
	}
	if owner.Status != cstore.ProjectStatusActive || !requestedRun(run) {
		return false, nil
	}
	judgment, judged := isJudged(value)
	if value.Remote.State != cstore.Open || !judged {
		return false, nil
	}
	head := value.Remote.HeadSHA
	required := approval.Required(judgment, &value.Remote)
	request, requested := value.ReviewRequest.Get()
	var ruled bool
	if required != 0 {
		kept := 0.0
		if review, ok := value.ProviderReview.Get(); ok && review.Required != nil {
			kept = *review.Required
		}
		ruled = requested && request.HeadSHA == head && request.Tier == judgment.Tier && kept >= required
	} else {
		ruled = nullableIs(value.RuleFreeHeadSHA, head)
	}
	if ruled {
		return false, nil
	}
	// While nobody qualifies for the head as Milo last counted it, Request keeps Milo's earlier rule.
	if counted, ok := value.Approvals.Get(); required != 0 && ok && counted.HeadSHA == head && len(counted.Eligible) == 0 &&
		len(providerIdentities(value)) > 0 {
		return false, nil
	}
	halted, err := a.applyHalted(ctx, owner, nil, false)
	if err != nil || halted != "" {
		return false, err
	}
	return a.IsCurrent(ctx, pull)
}

// Voided reports whether an open pull request of an active project in display or apply still shows on the
// provider a tier whose judgment is gone, so the next control pass withdraws it (see WithdrawVoided). project
// nil reads the stored one.
func (a *Automation) Voided(ctx context.Context, pull *Pull, project *cstore.Project) (bool, error) {
	owner, err := a.projectOr(ctx, project, pull.Value.ProjectID)
	if err != nil {
		return false, err
	}
	if owner.Status != cstore.ProjectStatusActive || reviewtier.ReviewMode(owner) == cstore.Manual {
		return false, nil
	}
	value := pull.Value
	_, judged := value.TierJudgment.Get()
	label, labelled := value.TierLabel.Get()
	comment, commented := value.TierComment.Get()
	shows := (labelled && label != "") || (commented && comment.Shows != nil && *comment.Shows)
	return value.Remote.State == cstore.Open && !judged && shows, nil
}

// WithdrawVoided withdraws the provider display of a tier whose judgment is gone (see Voided), as tier
// processing does for a state it reviews again. Nothing else is written, and a pull request whose display stands
// is left as it is.
func (a *Automation) WithdrawVoided(ctx context.Context, actor *cstore.User, projectID, id string) error {
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", id)
	if err != nil {
		return err
	}
	if err := check(pull.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return err
	}
	voided, err := a.Voided(ctx, pull, nil)
	if err != nil || !voided {
		return err
	}
	return a.invalidateDisplay(ctx, actor, pull, reviewdomain.ReviewAgain)
}

// holdUnjudged holds the current head of a Milo pull request on CodeCommit in apply to the high tier's
// approvals (or the repository protection's larger count) while no judgment of it is judged (see Unheld). The
// pool is the head's qualified reviewers; while none qualifies, the pool of Milo's earlier rule, or without one
// the project's reviewers under a count above their number. Only a hold of the head's own qualified reviewers
// while its review goes on (announce) names them in a request comment. It never fails: the write is receipted
// and read back, and a refused or unclear one, or a failed read of the head's reviews, is settled on a later
// pass of the head.
func (a *Automation) holdUnjudged(ctx context.Context, actor *cstore.User, project *cstore.Project, delivered *cstore.RunsClass,
	pullID string, announce bool) {
	pull, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", pullID)
	if err != nil {
		return
	}
	unheld, err := a.Unheld(ctx, pull, project, delivered)
	if err != nil || !unheld {
		return
	}
	known, err := a.reviewers(ctx, project.ID)
	if err != nil {
		return
	}
	hold, err := a.holdRule(ctx, project, pull.Value, known)
	if err != nil || len(hold.reviewers) == 0 {
		return
	}
	fingerprint := hash(jsjson.Obj("unjudged", pull.Value.ID, "head", pull.Value.Remote.HeadSHA))
	announced := announce && hold.qualified
	_, _ = a.requestReviewers(ctx, actor, project, pull,
		requestBasis{Tier: cstore.PullTierLabelHigh, Fingerprint: fingerprint, Announce: &announced}, hold.required, hold.reviewers, nil)
}

// holdRule is the rule a hold of the current head sets (see holdUnjudged): the high tier's approvals, or the
// repository protection's larger count, from the head's qualified reviewers; while none qualifies, see
// unqualifiedRule. It reads the head's reviews and commits.
func (a *Automation) holdRule(ctx context.Context, project *cstore.Project, pull *cstore.PullsClass, known []*cstore.ProjectReviewer) (holdRuleResult, error) {
	high := approval.Required(&cstore.PullTierJudgment{RequiredApprovals: float64(reviewtier.RequiredApprovals(cstore.PullTierLabelHigh))},
		&pull.Remote)
	count, err := a.count(ctx, project, pull, high)
	if err != nil {
		return holdRuleResult{}, err
	}
	if len(count.Eligible) > 0 {
		return holdRuleResult{required: high, reviewers: named(known, count.Eligible), qualified: true}, nil
	}
	return a.unqualifiedRule(pull, known, high), nil
}

// named are the reviewers with these identities, named as the project registered them.
func named(known []*cstore.ProjectReviewer, identities []string) []reviewerName {
	names := make([]reviewerName, len(identities))
	for i, identity := range identities {
		name := identity
		for _, reviewer := range known {
			if reviewer.Identity == identity {
				name = reviewer.DisplayName
				break
			}
		}
		names[i] = reviewerName{Identity: identity, DisplayName: name}
	}
	return names
}

// unqualifiedRule is the CodeCommit approval rule for required approvals while no reviewer qualifies for the
// pull request's head: the pool of Milo's earlier rule, or without one the project's active reviewers with a
// count above their number. No reviewers when the project has none either.
func (a *Automation) unqualifiedRule(pull *cstore.PullsClass, known []*cstore.ProjectReviewer, required float64) holdRuleResult {
	if earlier := providerIdentities(pull); len(earlier) > 0 {
		return holdRuleResult{required: required, reviewers: named(known, earlier)}
	}
	pool := []string{}
	for _, reviewer := range known {
		if reviewer.Status == cstore.ProjectReviewerStatusActive {
			pool = append(pool, reviewer.Identity)
		}
	}
	js.SortUTF16(pool)
	return holdRuleResult{required: max(required, float64(len(pool)+1)), reviewers: named(known, pool)}
}

// requestReviewers requests review from exactly reviewers for required approvals, once per head, tier and
// request: GitHub requested reviewers, or a CodeCommit approval rule whose pool is exactly them plus a comment.
// The write is receipted, confirmed by reading it back, and recorded with also together with what Milo's
// requests now leave on the provider. A judged request Milo confirmed before and no longer records is sent
// again under the next key of its sequence; one a read still shows in place is only recorded. Answers false
// when reviewHalted stops it, sending nothing.
func (a *Automation) requestReviewers(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, basis requestBasis,
	required float64, reviewers []reviewerName, also *jsjson.Object) (bool, error) {
	c := a.ctx
	identities := make([]string, len(reviewers))
	for i, reviewer := range reviewers {
		identities[i] = reviewer.Identity
	}
	js.SortUTF16(identities)
	digest := hash(jsjson.Obj("required", required, "identities", deliveryrecords.StringValues(identities)))
	value := pull.Value
	head := value.Remote.HeadSHA
	announce := basis.announces()
	rule := basis.rule()
	// A request already in place (also the hold of a head then judged high) is not sent again; a hold that
	// named nobody is still announced by the judgment's request of the same rule.
	if request, ok := value.ReviewRequest.Get(); ok && request.HeadSHA == head && request.Tier == basis.Tier && request.Digest == digest &&
		(request.RuleOnly == nil || !*request.RuleOnly || !announce) {
		if also == nil {
			also = jsjson.NewObject()
		}
		return true, a.record(ctx, value.ID, also, "", &rule)
	}
	raiseOnly := basis.At == nil && !announce
	halted, err := a.reviewHalted(ctx, actor, project, pull, basis.At != nil, raiseOnly)
	if err != nil || halted {
		return false, err
	}
	codecommit := project.Connection.Provider == cstore.Codecommit
	credential, err := a.credential(ctx, project)
	if err != nil {
		return false, err
	}
	remote := &value.Remote
	reconcile := func(ctx context.Context) (bool, bool, error) {
		state, err := c.Source.ReviewState(ctx, project.Connection, credential, remote, reviewdomain.MiloHeads(value))
		if err != nil {
			return false, false, err
		}
		// Only a read that shows the request in place establishes it; any other read leaves the outcome open.
		shown := reviewdomain.RequestShown(state, codecommit, int(required), identities)
		return shown, shown, nil
	}
	// A hold of an unjudged head stays outside the head's keys a merge waits on: the judgment's own request is
	// read back before any merge, and the merge reads the rule again. Each hold of the head is a write of its
	// own, since a head that returns after another head's rule replaced its hold is held again.
	base := value.ID + ":unjudged:" + head + ":" + digest
	if basis.At != nil {
		base = value.ID + ":" + head + ":" + string(basis.Tier) + ":" + digest + ":" + jsjson.FormatNumber(*basis.At)
	}
	key, err := a.actions.Sequenced(ctx, project.ID, cstore.OperationKindReviewRequest, base)
	if err != nil {
		return false, err
	}
	_, err = projectshandler.Perform(ctx, a.actions, projectshandler.Write[bool]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.OperationKindReviewRequest,
		Key:         key,
		TargetID:    value.ID,
		Fingerprint: basis.Fingerprint,
		TierWrite: jsjson.Obj("kind", "review_request", "headSha", head, "tier", string(basis.Tier),
			"identities", deliveryrecords.StringValues(identities), "digest", digest, "required", required, "ruleOnly", !announce),
		Guard: func(ctx context.Context) error {
			current, err := c.Project(ctx, actor.ID, project.ID, cstore.Contributor)
			if err != nil {
				return err
			}
			if err := c.Active(current); err != nil {
				return err
			}
			if err := check(reviewtier.ReviewMode(current) == cstore.Apply, domain.Conflict); err != nil {
				return err
			}
			halted, err := a.applyHalted(ctx, current, &current.Connection.Capabilities, raiseOnly)
			if err != nil {
				return err
			}
			if err := check(halted == "", domain.Conflict); err != nil {
				return err
			}
			stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", value.ID)
			if err != nil {
				return err
			}
			if basis.At == nil {
				_, judged := isJudged(stored.Value)
				return check(stored.Value.Remote.HeadSHA == head && !judged, domain.Conflict)
			}
			current2, err := a.IsCurrent(ctx, stored)
			if err != nil {
				return err
			}
			return check(current2, domain.Conflict)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (bool, error) {
			// A judged request is sent again only if it is no longer in place; its first write named the reviewers.
			send := basis.At == nil || !reviewdomain.Again(key)
			if !send {
				shown, _, err := reconcile(ctx)
				if err != nil {
					return false, err
				}
				send = !shown
			}
			if send {
				names := make([]sourceport.Reviewer, len(reviewers))
				for i, reviewer := range reviewers {
					names[i] = sourceport.Reviewer{Identity: reviewer.Identity, DisplayName: reviewer.DisplayName}
				}
				request := sourceport.ReviewRequest{Required: int(required), Reviewers: names}
				if !announce {
					request.Announce = new(bool)
				}
				if err := c.Source.RequestReview(ctx, project.Connection, credential, remote, request, authorize); err != nil {
					return false, err
				}
			}
			shown, _, err := reconcile(ctx)
			if err != nil {
				return false, err
			}
			if err := check(shown, domain.OutcomeUnknown); err != nil {
				return false, err
			}
			return true, nil
		},
		Reconcile: reconcile,
	})
	if err != nil {
		return false, err
	}
	latest, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", value.ID)
	if err != nil {
		return false, err
	}
	request := jsjson.Obj("headSha", head, "tier", string(basis.Tier), "identities", deliveryrecords.StringValues(identities), "digest", digest)
	if !announce {
		request.Set("ruleOnly", true)
	}
	// A CodeCommit rule is replaced as a whole; GitHub requests add to those already there.
	provider := jsjson.Obj("identities", deliveryrecords.StringValues(identities), "required", required)
	if !codecommit {
		provider = jsjson.Obj("identities", deliveryrecords.StringValues(sortedUnique(append(slices.Clone(providerIdentities(latest)), identities...))),
			"required", nil)
	}
	changes := spread(jsjson.Obj("reviewRequest", request, "providerReview", provider, "ruleFreeHeadSha", nil), also)
	// A rubric change may have voided the judgment while its rule was on the way.
	if err := a.record(ctx, value.ID, changes, projectshandler.ReceiptID(project.ID, cstore.OperationKindReviewRequest, key), &rule); err != nil {
		return false, err
	}
	return true, nil
}

// applyHalted is why apply cannot request reviews, write an approval rule or merge in the project now: a
// capability it needs that capabilities (nil: the project's recorded ones) leave unconfirmed, or, on
// CodeCommit, no active project reviewer, which a hold that only raises the rule (raiseOnly) does not need.
// Empty while Milo may.
func (a *Automation) applyHalted(ctx context.Context, project *cstore.Project, capabilities *cstore.Capabilities, raiseOnly bool) (string, error) {
	if capabilities == nil {
		capabilities = &project.Connection.Capabilities
	}
	unconfirmed := reviewdomain.ApplyUnconfirmed(capabilities)
	if unconfirmed != "" || project.Connection.Provider != cstore.Codecommit || raiseOnly {
		return unconfirmed, nil
	}
	known, err := a.reviewers(ctx, project.ID)
	if err != nil {
		return "", err
	}
	if anyActive(known) {
		return "", nil
	}
	return reviewdomain.NoActiveReviewer, nil
}

// unenforced is why the provider enforces no approval for a direct merge of the current head of an open
// CodeCommit pull request in apply that a request's change delivered: no project reviewer is active and Milo
// holds no rule on it. Empty otherwise, also for a head judged to need no approval.
func (a *Automation) unenforced(ctx context.Context, project *cstore.Project, pull *cstore.PullsClass) (string, error) {
	if !reviewtier.AppliesOnCodeCommit(project) {
		return "", nil
	}
	if pull.Remote.State != cstore.Open || len(providerIdentities(pull)) > 0 {
		return "", nil
	}
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, a.ctx, "runs", pull.RunID)
	if err != nil {
		return "", err
	}
	if !requestedRun(delivered) {
		return "", nil
	}
	if judgment, judged := isJudged(pull); judged && judgment.HeadSHA == pull.Remote.HeadSHA && approval.Required(judgment, &pull.Remote) == 0 {
		return "", nil
	}
	known, err := a.reviewers(ctx, project.ID)
	if err != nil {
		return "", err
	}
	if anyActive(known) {
		return "", nil
	}
	return reviewdomain.Unenforced, nil
}

// reviewHalted reports whether apply must not write a review request or approval rule for the pull request now.
// The connection's capabilities are read from the provider right before the write; while apply halts (see
// applyHalted) a judged pull request shows why and nothing is sent. A judged write waits while the judgment no
// longer stands; a hold of an unjudged head stands only while the head is still the one it holds and no
// judgment arrived meanwhile.
func (a *Automation) reviewHalted(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, judged, raiseOnly bool) (bool, error) {
	var reason string
	probe, err := a.ctx.CurrentSource(ctx, actor.ID, project.ID)
	if err == nil {
		reason, err = a.applyHalted(ctx, project, &probe.Capabilities, raiseOnly)
	}
	if err != nil {
		stored, err := deliveryrecords.RequireValue[cstore.Project](ctx, a.ctx, "projects", project.ID)
		if err != nil {
			return false, err
		}
		if reason, err = a.applyHalted(ctx, stored, &stored.Connection.Capabilities, raiseOnly); err != nil {
			return false, err
		}
		if reason == "" {
			reason = capabilitiesUnread
		}
	}
	if reason != "" {
		if judged {
			if err := a.record(ctx, pull.Value.ID, jsjson.Obj("mergeState", string(cstore.Blocked), "mergeReasons", []any{reason}), "", nil); err != nil {
				return false, err
			}
		}
		return true, nil
	}
	stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, a.ctx, "pulls", pull.Value.ID)
	if err != nil {
		return false, err
	}
	if judged {
		current, err := a.IsCurrent(ctx, stored)
		return !current, err
	}
	_, storedJudged := isJudged(stored.Value)
	return stored.Value.Remote.HeadSHA != pull.Value.Remote.HeadSHA || storedJudged, nil
}

// reviewState is a provider read as the approval rules take it.
func reviewState(state *sourceport.PullReviewState) *approval.ReviewState {
	reviews := make([]approval.Review, len(state.Reviews))
	for i, review := range state.Reviews {
		reviews[i] = approval.Review{Identity: review.Identity, State: approval.ReviewStatus(review.State), SHA: review.SHA, Bot: review.Bot}
	}
	commits := make([]approval.Commit, len(state.Commits))
	for i, commit := range state.Commits {
		commits[i] = approval.Commit{SHA: commit.SHA, AuthorIdentity: commit.AuthorIdentity, AuthorEmail: commit.AuthorEmail, Bot: commit.Bot,
			Parents: commit.Parents}
	}
	var rule *approval.Rule
	if state.Rule != nil {
		rule = &approval.Rule{Required: float64(state.Rule.Required), Members: state.Rule.Members, Overridden: state.Rule.Overridden}
	}
	return &approval.ReviewState{HeadSHA: state.HeadSHA, Reviews: reviews, Commits: commits, Requested: state.Requested, Rule: rule,
		Complete: state.Complete}
}

// count counts qualified approvals of the current head from the provider's reviews and commits. On CodeCommit a
// rule that differs from the one Milo set adds a reason, so Milo does not merge and shows why.
func (a *Automation) count(ctx context.Context, project *cstore.Project, pull *cstore.PullsClass, required float64) (*cstore.ApprovalCount, error) {
	c := a.ctx
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	state, err := c.Source.ReviewState(ctx, project.Connection, credential, &pull.Remote, reviewdomain.MiloHeads(pull))
	if err != nil {
		return nil, err
	}
	run, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.RunID)
	if err != nil {
		return nil, err
	}
	var requester *string
	if run.RequestID != nil && *run.RequestID != "" {
		request, err := deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *run.RequestID)
		if err != nil {
			return nil, err
		}
		requester = &request.InitiatorID
	}
	memberships, err := listValues[cstore.Membership](ctx, c, "memberships", project.ID)
	if err != nil {
		return nil, err
	}
	members := map[string]bool{}
	for _, member := range memberships {
		members[member.UserID] = true
	}
	solo := project.SoloOperation != nil && project.SoloOperation.Enabled
	var administrators map[string]bool
	if solo {
		if administrators, err = a.administrators(ctx, memberships); err != nil {
			return nil, err
		}
	}
	known, err := a.reviewers(ctx, project.ID)
	if err != nil {
		return nil, err
	}
	reviewers := make([]cstore.ProjectReviewer, len(known))
	for i, reviewer := range known {
		reviewers[i] = *reviewer
	}
	read := reviewState(state)
	if read.HeadSHA != pull.Remote.HeadSHA {
		read.Complete = false
	}
	count := approval.Count(approval.CountInput{State: read, Required: required, Reviewers: reviewers, Members: members,
		RequesterID: requester, MiloCommits: reviewdomain.MiloHeads(pull), Solo: solo, Administrators: administrators})
	if project.Connection.Provider == cstore.Codecommit && required > 0 {
		rule := state.Rule
		var requested []string
		request, ok := pull.ReviewRequest.Get()
		requestedHead := ok && request.HeadSHA == pull.Remote.HeadSHA
		if requestedHead {
			requested = request.Identities
		}
		kept, keptOK := pull.ProviderReview.Get()
		var differs bool
		if float64(len(count.Eligible)) < required {
			// While too few reviewers qualify, Milo keeps the rule it set before (or has none to set, since an empty
			// pool accepts anyone's approval): the shortage is the reason, and only a rule someone else removed,
			// changed or overrode differs.
			if rule != nil {
				differs = rule.Overridden || !keptOK || kept.Required == nil || *kept.Required != float64(rule.Required) ||
					!reviewdomain.SameSet(rule.Members, kept.Identities)
			} else {
				differs = keptOK
			}
		} else {
			// Otherwise Milo's rule must be exactly the one it set for this head: the required count, a pool of
			// exactly the reviewers it requested, all still qualified, and no override.
			differs = rule == nil || rule.Overridden || float64(rule.Required) != required || len(rule.Members) == 0 || !requestedHead ||
				!reviewdomain.SameSet(rule.Members, requested) ||
				slices.ContainsFunc(rule.Members, func(member string) bool { return !slices.Contains(count.Eligible, member) })
		}
		if differs {
			count.Reasons = append(count.Reasons, reviewdomain.RuleDiffers)
		}
	}
	return &count, nil
}

// administrators are the members holding the administrator role who are people: the installation agent, which
// never reviews, is left out whatever its role. A member whose user record is gone is still counted, so solo
// operation never applies on a guess.
func (a *Automation) administrators(ctx context.Context, memberships []*cstore.Membership) (map[string]bool, error) {
	administrators := map[string]bool{}
	for _, member := range memberships {
		if member.Role != cstore.Admin {
			continue
		}
		user, err := deliveryrecords.Get[cstore.User](ctx, a.ctx, "users", member.UserID)
		if err != nil {
			return nil, err
		}
		if user != nil && user.Value.Agent != nil && *user.Value.Agent {
			continue
		}
		administrators[member.UserID] = true
	}
	return administrators, nil
}

// Reconciler is whose authority a pull request is reconciled under: the first enabled member who still has
// contributor access to the project and, for a request's change, authority over that request's work — the actor
// of the run that delivered it, then the request's requester, then its assignee; otherwise an enabled
// administrator of the project. The installation agent never qualifies. When nobody qualifies, an open pull
// request of an active project shows why Milo stops processing it and the answer is nil; once somebody qualifies
// again that reason is dropped.
func (a *Automation) Reconciler(ctx context.Context, pull *Pull) (*cstore.User, error) {
	c := a.ctx
	run, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.Value.RunID)
	if err != nil {
		return nil, err
	}
	var request *cstore.WorkRequest
	candidates := []string{run.ActorID}
	if requestedRun(run) {
		if request, err = deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *run.RequestID); err != nil {
			return nil, err
		}
		candidates = append(candidates, request.InitiatorID)
		if request.AssigneeID != nil {
			candidates = append(candidates, *request.AssigneeID)
		}
	}
	var user *cstore.User
	for _, id := range deliveryrecords.Unique(candidates) {
		if id == "" {
			continue
		}
		// Without that authority, the next candidate is asked.
		candidate, err := c.User(ctx, id)
		if err != nil || (candidate.Agent != nil && *candidate.Agent) {
			continue
		}
		if request != nil {
			_, err = c.OwnRequest(ctx, candidate.ID, request)
		} else {
			_, err = c.Project(ctx, candidate.ID, pull.Value.ProjectID, cstore.Contributor)
		}
		if err != nil {
			continue
		}
		user = candidate
		break
	}
	if user == nil {
		if user, err = c.Administrator(ctx, pull.Value.ProjectID); err != nil {
			return nil, err
		}
	}
	latest, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
	if err != nil {
		return nil, err
	}
	shown := slices.Contains(latest.MergeReasons, reviewdomain.NoReconciler)
	if user != nil && shown {
		kept := []string{}
		for _, reason := range latest.MergeReasons {
			if reason != reviewdomain.NoReconciler {
				kept = append(kept, reason)
			}
		}
		if err := a.record(ctx, pull.Value.ID, jsjson.Obj("mergeState", string(cstore.NotRequested), "mergeReasons", deliveryrecords.StringValues(kept)), "", nil); err != nil {
			return nil, err
		}
	}
	if user == nil && !shown && latest.Remote.State == cstore.Open {
		project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", pull.Value.ProjectID)
		if err != nil {
			return nil, err
		}
		if project.Status == cstore.ProjectStatusActive {
			if err := a.record(ctx, pull.Value.ID, jsjson.Obj("mergeState", string(cstore.Blocked), "mergeReasons", []any{reviewdomain.NoReconciler}), "", nil); err != nil {
				return nil, err
			}
		}
	}
	return user, nil
}
