package automation

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// SetReviewMode is the administrator's choice of how tiers are processed. apply needs confirmed CI reads,
// reviewer requests with approval reads, conditional merge, at least one required external CI and, on
// CodeCommit, an active project reviewer (see applyHalted); otherwise it is refused (not_ready) and the project
// stays as it was. What the new mode no longer allows is withdrawn right after; a withdrawal that fails or
// stays unclear is finished by the control loop, and the changed mode stands.
func (a *Automation) SetReviewMode(ctx context.Context, actor *cstore.User, projectID string, mode cstore.ProjectReviewMode,
	revision float64) (*Project, error) {
	c := a.ctx
	if err := check(slices.Contains([]cstore.ProjectReviewMode{cstore.Manual, cstore.Display, cstore.Apply}, mode), domain.InvalidInput); err != nil {
		return nil, err
	}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if mode == cstore.Apply {
		probe, err := c.CurrentSource(ctx, actor.ID, projectID)
		if err != nil {
			return nil, err
		}
		profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
		if err != nil {
			return nil, err
		}
		halted, err := a.applyHalted(ctx, project, &probe.Capabilities, false)
		if err != nil {
			return nil, err
		}
		if err := check(halted == "" && len(profile.RequiredCi) > 0, domain.NotReady); err != nil {
			return nil, err
		}
	}
	var changed *Project
	err = c.Write(ctx, actor.ID, projectID, "project.review_mode", projectID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Project](ctx, c, "projects", projectID)
		if err != nil {
			return err
		}
		if err := check(current.Value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		changed, err = deliveryrecords.Put[cstore.Project](ctx, c, "projects",
			current.Object.Clone().Set("reviewMode", string(mode)).Set("updatedAt", c.Now()), current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	// The changed mode stands; every remote pass withdraws again.
	_ = a.WithdrawAllDisallowed(ctx, actor, projectID)
	return changed, nil
}

// SetSoloOperation is the administrator's choice of solo operation for the project at its revision, recorded
// with that administrator and the time and in the project's audit log. It changes no remote state: each later
// approval count reads it, and counts the requester's own approval only while it applies (see
// approval.SoloApplies).
func (a *Automation) SetSoloOperation(ctx context.Context, actor *cstore.User, projectID string, enabled bool, revision float64) (*Project, error) {
	c := a.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
		return nil, err
	}
	var changed *Project
	err := c.Write(ctx, actor.ID, projectID, "project.solo_operation", projectID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Admin); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Project](ctx, c, "projects", projectID)
		if err != nil {
			return err
		}
		if err := check(current.Value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		now := c.Now()
		changed, err = deliveryrecords.Put[cstore.Project](ctx, c, "projects", current.Object.Clone().
			Set("soloOperation", jsjson.Obj("enabled", enabled, "changedBy", actor.ID, "changedAt", now)).Set("updatedAt", now),
			current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	return changed, nil
}

// WithdrawAllDisallowed withdraws what the project's processing mode does not allow from every pull request
// Milo still records it on, also one tier processing no longer judges (a cancelled request, a closed pull
// request); only a merged one keeps the record it merged with. Milo's record of a request or display stays
// until a provider read confirms it is gone, so a withdrawal that failed is admitted again on the next call and
// one whose answer was lost is read back, never sent again. In every mode, tier writes whose outcome is unclear
// are settled first (see settleTierWrites).
func (a *Automation) WithdrawAllDisallowed(ctx context.Context, actor *cstore.User, projectID string) error {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return err
	}
	// What a write whose answer was lost left on the provider is recorded first, so it is withdrawn as well;
	// one that left nothing is settled, so a mode that still wants it sends it again.
	if err := a.settleTierWrites(ctx, project); err != nil {
		return err
	}
	// apply allows everything Milo writes for a tier.
	if reviewtier.ReviewMode(project) == cstore.Apply {
		return nil
	}
	pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", projectID)
	if err != nil {
		return err
	}
	for _, pull := range pulls {
		if reviewdomain.HoldsTierWrites(pull.Value) {
			// Each write is receipted; the next call admits a failed one again or reads an unclear one back.
			_ = a.withdrawDisallowed(ctx, actor, pull)
		}
	}
	return nil
}

// settleTierWrites reads back each tier write of the project whose outcome is unclear, or that the provider
// confirmed while Milo's pull request record of it was never written (see reviewhandler.UnsettledTierWrite),
// whatever the processing mode, on a pull request that is not merged, and settles it by what the read shows
// there (see settleTierWrite). Nothing is sent here: a write a read cannot settle keeps its receipt, and is
// read again on the next call.
func (a *Automation) settleTierWrites(ctx context.Context, project *cstore.Project) error {
	c := a.ctx
	operations, err := listRecords[cstore.Operation](ctx, c, "operations", project.ID)
	if err != nil {
		return err
	}
	for _, operation := range operations {
		write, ok := deliveryrecords.Member(operation.Object, "tierWrite").(*jsjson.Object)
		if !ok || !jsjson.Truthy(write) || !reviewhandler.UnsettledTierWrite(operation.Value, float64(c.Now())) {
			continue
		}
		pull, err := deliveryrecords.Get[cstore.PullsClass](ctx, c, "pulls", operation.Value.TargetID)
		if err != nil {
			return err
		}
		if pull == nil || pull.Value.ProjectID != project.ID || pull.Value.Remote.State == cstore.RemotePullStateMerged {
			continue
		}
		// The receipt stays unsettled; the next call reads it again.
		_ = a.settleTierWrite(ctx, project, pull, operation, write)
	}
	return nil
}

// remains is what a read back of a tier write found of it on the provider: whether any of its artifact
// remains, and for a comment the comment as Milo then records it, for a review request whether the write's
// own effect is in place and the identities its withdrawal removes.
type remains struct {
	remains    bool
	comment    *jsjson.Object
	effect     bool
	identities []string
	kind       string
}

// object is the read's answer as the TypeScript settlement keeps it on a receipt.
func (r remains) object() any {
	if !r.remains {
		return jsjson.Obj("remains", false)
	}
	switch r.kind {
	case "tier_comment":
		return jsjson.Obj("remains", true, "comment", r.comment)
	case "review_request":
		return jsjson.Obj("remains", true, "effect", r.effect, "identities", deliveryrecords.StringValues(r.identities))
	}
	return jsjson.Obj("remains", true)
}

// settleTierWrite reads one unsettled tier write back from the provider and settles it by what the pull
// request shows, judged as the withdrawal of that kind confirms its own outcome by reading. While Milo's tier
// artifact of the write is still there — the write's own effect, or the label, comment, reviewer requests or
// approval rule a person changed since — it is recorded as the write itself would have recorded it, so the
// withdrawal removes it. Once none of it is left, the receipt is settled as no longer present and nothing is
// recorded. An unclear receipt is settled so only once it was last recorded ports.StoppedAdmissionMS ago, so
// no write still in flight can land after the read. A confirmed write is done, so a read settles it right
// away, and one Milo's record already covers needs no read. The record and the receipt's unrecorded mark change
// in one transaction.
func (a *Automation) settleTierWrite(ctx context.Context, project *cstore.Project, pull *Pull, operation *Operation, write *jsjson.Object) error {
	c := a.ctx
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	confirmed := operation.Value.State == cstore.OperationStateConfirmed
	kind, _ := write.String("kind")
	gone := func() (remains, bool) {
		if confirmed || float64(c.Now())-operation.Value.UpdatedAt >= ports.StoppedAdmissionMS {
			return remains{kind: kind}, true
		}
		return remains{}, false
	}
	// A confirmed receipt is not confirmed again; an unclear one is confirmed with what the read establishes.
	read := func(reconcile func(ctx context.Context) (remains, bool, error)) (remains, bool, error) {
		if confirmed {
			return reconcile(ctx)
		}
		return projectshandler.ReadBack(ctx, a.actions, operation.Value.ID, reconcile, func(r remains) any { return r.object() })
	}
	settle := func(changes *jsjson.Object) error {
		return a.record(ctx, pull.Value.ID, changes, operation.Value.ID, nil)
	}
	stored := pull.Value
	switch kind {
	case "tier_label":
		// Any recorded tier label has its withdrawal remove them all, and display replaces one that differs.
		if label, ok := stored.TierLabel.Get(); confirmed && ok && label != "" {
			return settle(jsjson.NewObject())
		}
		result, found, err := read(func(ctx context.Context) (remains, bool, error) {
			remote, err := c.Source.Pull(ctx, target(project), credential, stored.Remote.RemoteID)
			if err != nil {
				return remains{}, false, err
			}
			// Every tier label is Milo's: its withdrawal removes them all and is confirmed once none is left.
			if slices.ContainsFunc(remote.Labels, reviewtier.IsTierLabel) {
				return remains{remains: true, kind: kind}, true, nil
			}
			r, ok := gone()
			return r, ok, nil
		})
		if err != nil || !found {
			return err
		}
		if result.remains {
			return settle(jsjson.Obj("tierLabel", deliveryrecords.Member(write, "tier")))
		}
		return settle(jsjson.NewObject())
	case "tier_comment":
		digest := deliveryrecords.Member(write, "digest")
		if comment, ok := stored.TierComment.Get(); confirmed && ok && comment.Digest == digest {
			return settle(jsjson.NewObject())
		}
		result, found, err := read(func(ctx context.Context) (remains, bool, error) {
			found, err := c.Source.TierComment(ctx, project.Connection, credential, &stored.Remote)
			if err != nil {
				return remains{}, false, err
			}
			if found == nil {
				r, ok := gone()
				return r, ok, nil
			}
			shown := hash(found.Body)
			if shown == digest {
				return remains{remains: true, kind: kind, comment: jsjson.Obj("id", found.ID, "digest", shown, "shows", deliveryrecords.Member(write, "shows"))}, true, nil
			}
			// The comment as Milo records it already holds nothing of this write.
			if comment, ok := stored.TierComment.Get(); ok && comment.ID == found.ID && comment.Digest == shown {
				r, ok := gone()
				return r, ok, nil
			}
			// A person changed Milo's comment, which may still show a tier: a withdrawal says that none applies.
			return remains{remains: true, kind: kind, comment: jsjson.Obj("id", found.ID, "digest", shown, "shows", true)}, true, nil
		})
		if err != nil || !found {
			return err
		}
		if result.remains {
			return settle(jsjson.Obj("tierComment", result.comment))
		}
		return settle(jsjson.NewObject())
	}
	head, _ := write.String("headSha")
	writeDigest, _ := write.String("digest")
	if request, ok := stored.ReviewRequest.Get(); confirmed && ok && request.HeadSHA == head && request.Digest == writeDigest {
		return settle(jsjson.NewObject())
	}
	codecommit := project.Connection.Provider == cstore.Codecommit
	identities := deliveryrecords.Texts(deliveryrecords.Member(write, "identities"))
	required, _ := write.Number("required")
	result, found, err := read(func(ctx context.Context) (remains, bool, error) {
		state, err := c.Source.ReviewState(ctx, project.Connection, credential, &stored.Remote, reviewdomain.MiloHeads(stored))
		if err != nil {
			return remains{}, false, err
		}
		if reviewdomain.RequestShown(state, codecommit, int(required), identities) {
			return remains{remains: true, kind: kind, effect: true, identities: identities}, true, nil
		}
		// What its withdrawal removes and confirms gone: Milo's approval rule, or its requests of these reviewers.
		left := []string{}
		if codecommit {
			if state.Rule != nil {
				left = identities
			}
		} else {
			for _, identity := range identities {
				if slices.Contains(state.Requested, identity) {
					left = append(left, identity)
				}
			}
		}
		if len(left) > 0 {
			return remains{remains: true, kind: kind, effect: false, identities: left}, true, nil
		}
		r, ok := gone()
		return r, ok, nil
	})
	if err != nil || !found {
		return err
	}
	if !result.remains {
		return settle(jsjson.NewObject())
	}
	latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", stored.ID)
	if err != nil {
		return err
	}
	ruled := jsjson.Obj("identities", deliveryrecords.Member(write, "identities"), "required", deliveryrecords.Member(write, "required"))
	changes := jsjson.NewObject()
	// Only the write's own effect is the request Milo confirmed for the head.
	if result.effect && latest.Value.Remote.HeadSHA == head {
		request := jsjson.Obj("headSha", deliveryrecords.Member(write, "headSha"), "tier", deliveryrecords.Member(write, "tier"),
			"identities", deliveryrecords.Member(write, "identities"), "digest", deliveryrecords.Member(write, "digest"))
		if jsjson.Truthy(deliveryrecords.Member(write, "ruleOnly")) {
			request.Set("ruleOnly", true)
		}
		changes.Set("reviewRequest", request)
		// A rule of the high tier's count holds the head whatever judgment it was written for.
		if deliveryrecords.Member(write, "tier") == string(cstore.PullTierLabelHigh) {
			changes.Set("voidedRuleHeadSha", nil)
		}
	}
	earlier := deliveryrecords.Member(latest.Object, "providerReview")
	if codecommit {
		if result.effect || deliveryrecords.Nullish(earlier) {
			changes.Set("providerReview", ruled)
		} else {
			changes.Set("providerReview", earlier)
		}
		changes.Set("ruleFreeHeadSha", nil)
	} else {
		var kept []string
		if review, ok := latest.Value.ProviderReview.Get(); ok {
			kept = review.Identities
		}
		changes.Set("providerReview", jsjson.Obj("identities", deliveryrecords.StringValues(sortedUnique(append(slices.Clone(kept), result.identities...))),
			"required", nil))
	}
	return settle(changes)
}

// withdrawDisallowed withdraws what Milo showed or requested on a pull request that its project's processing
// mode does not allow: outside apply its reviewer requests and approval rule; in manual also its tier label,
// and its tier comment then says that no tier applies. Every write is confirmed by reading the provider back.
func (a *Automation) withdrawDisallowed(ctx context.Context, actor *cstore.User, pull *Pull) error {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, pull.Value.ProjectID, cstore.Contributor)
	if err != nil {
		return err
	}
	mode := reviewtier.ReviewMode(project)
	if mode != cstore.Apply {
		if err := a.withdrawReview(ctx, actor, project, pull); err != nil {
			return err
		}
	}
	latest, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
	if err != nil {
		return err
	}
	label, labelled := latest.Value.TierLabel.Get()
	comment, commented := latest.Value.TierComment.Get()
	if mode == cstore.Manual && ((labelled && label != "") || (commented && comment.Shows != nil && *comment.Shows)) {
		return a.invalidateDisplay(ctx, actor, latest, reviewdomain.ManualOnly)
	}
	return nil
}

// withdrawal is one receipted withdrawal of identities from a pull request's review: what counts as withdrawn,
// and the key, fingerprint and guard of its receipt.
type withdrawal struct {
	identities  []string
	withdrawn   func(state *sourceport.PullReviewState) bool
	key         string
	fingerprint string
	guard       func(ctx context.Context) error
}

// withdrawReview withdraws the reviewer requests or CodeCommit approval rule Milo confirmed for the pull
// request, also those an earlier head left on the provider, since a push keeps them.
func (a *Automation) withdrawReview(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull) error {
	c := a.ctx
	request, requested := pull.Value.ReviewRequest.Get()
	provider, provided := pull.Value.ProviderReview.Get()
	if !requested && !provided {
		return nil
	}
	var asked []string
	if requested {
		asked = append(asked, request.Identities...)
	}
	if provided {
		asked = append(asked, provider.Identities...)
	}
	asked = sortedUnique(asked)
	codecommit := project.Connection.Provider == cstore.Codecommit
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	mode := reviewtier.ReviewMode(project)
	head := pull.Value.Remote.HeadSHA
	err = a.withdrawReviewers(ctx, actor, project, pull, credential, withdrawal{
		identities: asked,
		withdrawn: func(state *sourceport.PullReviewState) bool {
			if codecommit {
				return state.Rule == nil
			}
			return !slices.ContainsFunc(asked, func(identity string) bool { return slices.Contains(state.Requested, identity) })
		},
		key: pull.Value.ID + ":" + head + ":withdraw:" + string(mode) + ":" + jsjson.FormatNumber(project.Revision),
		fingerprint: hash(jsjson.Obj("withdraw", pull.Value.ID, "head", head, "mode", string(mode),
			"asked", deliveryrecords.StringValues(asked))),
		guard: func(ctx context.Context) error {
			current, err := c.Project(ctx, actor.ID, project.ID, cstore.Contributor)
			if err != nil {
				return err
			}
			if err := c.Active(current); err != nil {
				return err
			}
			return check(reviewtier.ReviewMode(current) != cstore.Apply, domain.Conflict)
		},
	})
	if err != nil {
		return err
	}
	return a.record(ctx, pull.Value.ID, jsjson.Obj("reviewRequest", nil, "providerReview", nil, "approvals", nil), "", nil)
}

// withdrawReviewers sends one receipted withdrawal of the identities from the pull request's review, read back
// first and after, so a withdrawal the provider already shows is never sent again. The caller owns the key,
// the fingerprint, the guard and what counts as withdrawn.
func (a *Automation) withdrawReviewers(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull,
	credential sourceport.Credential, w withdrawal) error {
	c := a.ctx
	reconcile := func(ctx context.Context) (bool, bool, error) {
		state, err := c.Source.ReviewState(ctx, project.Connection, credential, &pull.Value.Remote, reviewdomain.MiloHeads(pull.Value))
		if err != nil {
			return false, false, err
		}
		if w.withdrawn(state) {
			return true, true, nil
		}
		return false, false, nil
	}
	_, err := projectshandler.Perform(ctx, a.actions, projectshandler.Write[bool]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.OperationKindReviewRequest,
		Key:         w.key,
		TargetID:    pull.Value.ID,
		Fingerprint: w.fingerprint,
		Guard:       w.guard,
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (bool, error) {
			_, done, err := reconcile(ctx)
			if err != nil {
				return false, err
			}
			if !done {
				if err := c.Source.WithdrawReview(ctx, project.Connection, credential, &pull.Value.Remote, w.identities, authorize); err != nil {
					return false, err
				}
			}
			_, done, err = reconcile(ctx)
			if err != nil {
				return false, err
			}
			if err := check(done, domain.OutcomeUnknown); err != nil {
				return false, err
			}
			return true, nil
		},
		Reconcile: reconcile,
	})
	return err
}

// retract withdraws the GitHub reviewer requests Milo made of people who no longer qualify for the current head
// (a released reviewer, an author of a human commit): every identity of Milo's requests outside keep. A request
// a person made stays. Such a person's approval never counts, so this never holds up a review or a merge: the
// write is receipted and read back, and an unclear or refused one is settled on a later pass.
func (a *Automation) retract(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull, keep []string) error {
	c := a.ctx
	var outstanding []string
	if review, ok := pull.Value.ProviderReview.Get(); ok {
		outstanding = review.Identities
	}
	stale := []string{}
	for _, identity := range outstanding {
		if !slices.Contains(keep, identity) {
			stale = append(stale, identity)
		}
	}
	js.SortUTF16(stale)
	if project.Connection.Provider == cstore.Codecommit || len(stale) == 0 {
		return nil
	}
	head := pull.Value.Remote.HeadSHA
	err := func() error {
		credential, err := a.credential(ctx, project)
		if err != nil {
			return err
		}
		key, err := a.actions.Sequenced(ctx, project.ID, cstore.OperationKindReviewRequest,
			pull.Value.ID+":retract:"+head+":"+hash(deliveryrecords.StringValues(stale)))
		if err != nil {
			return err
		}
		return a.withdrawReviewers(ctx, actor, project, pull, credential, withdrawal{
			identities: stale,
			withdrawn: func(state *sourceport.PullReviewState) bool {
				return !slices.ContainsFunc(stale, func(identity string) bool { return slices.Contains(state.Requested, identity) })
			},
			key:         key,
			fingerprint: hash(jsjson.Obj("retract", pull.Value.ID, "head", head, "stale", deliveryrecords.StringValues(stale))),
			guard: func(ctx context.Context) error {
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
				stored, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
				if err != nil {
					return err
				}
				return check(stored.Remote.HeadSHA == head, domain.Conflict)
			},
		})
	}()
	if err != nil {
		// Receipted: a later pass reads an unclear withdrawal back instead of sending it again.
		return nil
	}
	latest, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
	if err != nil {
		return err
	}
	left := []string{}
	if review, ok := latest.ProviderReview.Get(); ok {
		for _, identity := range review.Identities {
			if !slices.Contains(stale, identity) {
				left = append(left, identity)
			}
		}
	}
	var provider any
	if len(left) > 0 {
		provider = jsjson.Obj("identities", deliveryrecords.StringValues(left), "required", nil)
	}
	return a.record(ctx, pull.Value.ID, jsjson.Obj("providerReview", provider), "", nil)
}

// clearApprovalRule removes, for a judged CodeCommit tier that needs no approval, Milo's approval rule,
// receipted and read back, and records the head as the one that judgment left without a rule, which keeps the
// head unheld only while that judgment stands (see Unheld and reviewdomain.Unvoided).
func (a *Automation) clearApprovalRule(ctx context.Context, actor *cstore.User, project *cstore.Project, pull *Pull,
	judgment *cstore.PullTierJudgment) error {
	c := a.ctx
	credential, err := a.credential(ctx, project)
	if err != nil {
		return err
	}
	read := func(ctx context.Context) (*sourceport.PullReviewState, error) {
		return c.Source.ReviewState(ctx, project.Connection, credential, &pull.Value.Remote, reviewdomain.MiloHeads(pull.Value))
	}
	head := pull.Value.Remote.HeadSHA
	basis := judgmentBasis(judgment).rule()
	state, err := read(ctx)
	if err != nil {
		return err
	}
	if state.Rule == nil {
		_, provided := pull.Value.ProviderReview.Get()
		free, freed := pull.Value.RuleFreeHeadSHA.Get()
		voided, _ := pull.Value.VoidedRuleHeadSHA.Get()
		if provided || !freed || free != head || voided != "" {
			return a.record(ctx, pull.Value.ID, jsjson.Obj("providerReview", nil, "ruleFreeHeadSha", head), "", &basis)
		}
		return nil
	}
	halted, err := a.reviewHalted(ctx, actor, project, pull, true, false)
	if err != nil || halted {
		return err
	}
	key, err := a.actions.Sequenced(ctx, project.ID, cstore.OperationKindReviewRequest,
		pull.Value.ID+":"+head+":clear:"+jsjson.FormatNumber(judgment.At))
	if err != nil {
		return err
	}
	cleared := func(ctx context.Context) (bool, bool, error) {
		state, err := read(ctx)
		if err != nil {
			return false, false, err
		}
		if state.Rule != nil {
			return false, false, nil
		}
		return true, true, nil
	}
	_, err = projectshandler.Perform(ctx, a.actions, projectshandler.Write[bool]{
		Actor:       actor,
		ProjectID:   project.ID,
		Kind:        cstore.OperationKindReviewRequest,
		Key:         key,
		TargetID:    pull.Value.ID,
		Fingerprint: judgment.Fingerprint,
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
			halted, err := a.applyHalted(ctx, current, nil, false)
			if err != nil {
				return err
			}
			if err := check(halted == "", domain.Conflict); err != nil {
				return err
			}
			stored, err := deliveryrecords.Require[cstore.PullsClass](ctx, c, "pulls", pull.Value.ID)
			if err != nil {
				return err
			}
			fresh, err := a.IsCurrent(ctx, stored)
			if err != nil {
				return err
			}
			return check(fresh, domain.Conflict)
		},
		Mutate: func(ctx context.Context, authorize func(ctx context.Context) error) (bool, error) {
			if err := c.Source.RequestReview(ctx, project.Connection, credential, &pull.Value.Remote,
				sourceport.ReviewRequest{Required: 0, Reviewers: []sourceport.Reviewer{}}, authorize); err != nil {
				return false, err
			}
			_, done, err := cleared(ctx)
			if err != nil {
				return false, err
			}
			if err := check(done, domain.OutcomeUnknown); err != nil {
				return false, err
			}
			return true, nil
		},
		Reconcile: cleared,
	})
	if err != nil {
		return err
	}
	return a.record(ctx, pull.Value.ID, jsjson.Obj("reviewRequest", nil, "providerReview", nil, "ruleFreeHeadSha", head), "", &basis)
}
