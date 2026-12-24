package automation

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"
	"time"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The reasons a validation case's judgment stops with.
const (
	caseUnread     = "검증 사례의 고정한 차이를 읽지 못했습니다."
	caseUnfinished = "검증 사례의 리뷰 작업을 마치지 못했습니다."
	caseModels     = "검증 사례마다 다른 리뷰 모델이 쓰였습니다."
	// rubricChanged is why every open pull request is reviewed again once the active rubric revision changed.
	rubricChanged = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다."
)

// policyRef names a stored policy's revision for a validation's agent trace.
func policyRef(policy *cstore.Policy) PolicyRef {
	return PolicyRef{ID: policy.ID, ProjectID: policy.ProjectID, Revision: policy.Revision}
}

// Validate judges each human-confirmed validation case with the draft rubric through the same review task and
// tier synthesis as live pull requests, and records the outcome against the tier the person confirmed. A
// revision on which an under-tier was ever recorded, or whose content equals one that recorded it, is not
// validated; every validation includes each case that recorded an under-tier in the project, and one after a
// validation that left unknown outcomes includes all of that validation's cases. What a validation judged is
// kept however it ends: the first under-tier ends it and is recorded at once, and the unknown outcomes of a
// validation that fails afterwards still bind the revision's next validation. A later dispatcher pass (step)
// continues where an earlier one recorded the validation.
func (a *Automation) Validate(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, exampleIDs []string,
	step *ValidationStep) (*Policy, error) {
	rows := []cstore.TierValidationRow{}
	if step != nil && step.Progress != nil {
		rows = append(rows, step.Progress.Rows...)
	}
	reviewed := []runtimeplatform.ModelCallRound{}
	policy, err := a.validateCases(ctx, actor, projectID, id, revision, exampleIDs, &rows, &reviewed, step)
	detached := false
	if err != nil {
		detached = errors.Is(err, runtimeplatform.ErrWorkDetached)
		if !detached {
			if kept := a.keepUnknown(ctx, actor, projectID, id, rows); kept != nil {
				err = kept
			}
		}
	}
	// The validation's outcome is recorded however it ended, an under-tier or a failure included, so the review
	// rounds not traced yet go to its agent trace. A pass that detached leaves its case's review to the pass that
	// follows it, which reports that review again.
	if !detached {
		a.traceReviews(ctx, PolicyRef{ID: id, ProjectID: projectID, Revision: revision}, exampleIDs, &reviewed)
	}
	if err != nil {
		return nil, err
	}
	return policy, nil
}

// TraceCollectedReview traces a case review whose output a call collected without following it — its
// validation failed, or judged its case without it, before the review ended — in the trace of the validation
// that names it. A validation that still runs and follows that review traces it itself once its case is
// recorded, so the review is left to it. A review no validation job names, from a validation run outside the
// dispatcher, names no validation to trace it in and is left out. Observation only: it never fails.
func (a *Automation) TraceCollectedReview(ctx context.Context, round runtimeplatform.ModelCallRound) {
	if a.OnValidationRound == nil {
		return
	}
	// Observation never changes the work it describes.
	defer func() { _ = recover() }()
	jobs, err := listValues[cstore.ControlJob](ctx, a.ctx, "controlJobs", "")
	if err != nil {
		return
	}
	for _, job := range jobs {
		progress, ok := job.Progress.Get()
		if job.Action != cstore.PolicyValidate || job.ExpectedRevision == nil || !ok {
			continue
		}
		judged := slices.Contains(progress.Consumed, round.WorkID)
		if !judged && (progress.WorkID == nil || *progress.WorkID != round.WorkID) {
			continue
		}
		if !judged && job.State == cstore.ControlJobStateRunning {
			return
		}
		policy := PolicyRef{ID: job.TargetID, ProjectID: job.ProjectID, Revision: *job.ExpectedRevision}
		_ = a.OnValidationRound(ctx, policy, job.ExampleIDS, round)
		return
	}
}

// traceReviews hands review rounds of a validation whose cases' outcomes are recorded to the validation's agent
// trace, and empties rounds. Observation only: it never fails the validation.
func (a *Automation) traceReviews(ctx context.Context, policy PolicyRef, exampleIDs []string, rounds *[]runtimeplatform.ModelCallRound) {
	taken := *rounds
	*rounds = []runtimeplatform.ModelCallRound{}
	for _, round := range taken {
		if a.OnValidationRound == nil {
			continue
		}
		func() {
			defer func() { _ = recover() }()
			_ = a.OnValidationRound(ctx, policy, exampleIDs, round)
		}()
	}
}

// storedJSON is a stored record's JSON text.
func storedJSON(record *jsjson.Object) json.RawMessage {
	return json.RawMessage(jsjson.MustStringify(record))
}

// validateCases judges the validation's cases after those rows already holds, appending each row to rows and
// each collected review round to reviewed, and records the result (see Validate).
func (a *Automation) validateCases(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, exampleIDs []string,
	rows *[]cstore.TierValidationRow, reviewed *[]runtimeplatform.ModelCallRound, step *ValidationStep) (*Policy, error) {
	c := a.ctx
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	policy, err := deliveryrecords.Require[cstore.Policy](ctx, c, "policies", id)
	if err != nil {
		return nil, err
	}
	if err := check(policy.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return nil, err
	}
	if err := check(policy.Value.Revision == revision && policy.Value.Status == cstore.PolicyStatusDraft, domain.Conflict); err != nil {
		return nil, err
	}
	if err := check(policy.Value.Rubric != nil, domain.NotReady); err != nil {
		return nil, err
	}
	if err := check(len(exampleIDs) > 0 && len(deliveryrecords.Unique(exampleIDs)) == len(exampleIDs), domain.InvalidInput); err != nil {
		return nil, err
	}
	record, err := a.underTierRecord(ctx, projectID)
	if err != nil {
		return nil, err
	}
	if err := reviewdomain.Revalidation(storedJSON(policy.Object), exampleIDs, record); err != nil {
		return nil, err
	}
	training := []*cstore.Example{}
	for _, exampleID := range policy.Value.TrainingIDS {
		example, err := deliveryrecords.RequireValue[cstore.Example](ctx, c, "examples", exampleID)
		if err != nil {
			return nil, err
		}
		training = append(training, example)
	}
	cases := []*cstore.Example{}
	for _, exampleID := range exampleIDs {
		example, err := deliveryrecords.RequireValue[cstore.Example](ctx, c, "examples", exampleID)
		if err != nil {
			return nil, err
		}
		cases = append(cases, example)
	}
	valid := true
	for _, example := range cases {
		used := slices.ContainsFunc(training, func(item *cstore.Example) bool { return item.Remote.URL == example.Remote.URL })
		if example.ProjectID != projectID || example.Purpose != cstore.Validation || example.Tier == nil ||
			*example.Tier == "" || used {
			valid = false
		}
	}
	if err := check(valid, domain.InvalidInput); err != nil {
		return nil, err
	}
	context_, err := a.validationContext(ctx, projectID, policy, exampleIDs)
	if err != nil {
		return nil, err
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	credential, err := a.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	var progress *ValidationProgress
	if step != nil {
		progress = step.Progress
	}
	var used *cstore.ReviewRevision
	consumed := []string{}
	attach := ""
	if progress != nil {
		used = progress.Used
		consumed = append(consumed, progress.Consumed...)
		if progress.WorkID != nil && *progress.WorkID != "" && !slices.Contains(consumed, *progress.WorkID) {
			attach = *progress.WorkID
		}
	}
	ref := policyRef(policy.Value)
	rubricValue := deliveryrecords.Member(policy.Object, "rubric")
	for _, example := range cases[min(len(*rows), len(cases)):] {
		// A case is the diff its marking fixed, on the head and target it fixed: whatever its pull request
		// shows now, or whether it can still be read, does not change what the person confirmed.
		remote := &example.Remote
		var review *cstore.PullReview
		var model string
		var stopped *string
		var worked *string
		if attach != "" {
			followed := attach
			worked = &followed
		}
		// A followed review keeps the deadline that began when its case's review started.
		since := float64(c.Now())
		if attach != "" && progress != nil && progress.Since != nil {
			since = *progress.Since
		}
		remainingMS := math.Max(1, since+reviewdomain.ValidationDeadlineMS-float64(c.Now()))
		snapshot, err := c.Source.Snapshot(ctx, project.Connection, credential, remote.HeadSHA)
		if err != nil {
			if errors.Is(err, runtimeplatform.ErrWorkDetached) {
				return nil, err
			}
			snapshot = nil
		}
		if snapshot == nil {
			reason := caseUnread
			stopped = &reason
		} else {
			result, err := a.assessCase(ctx, project, remote, snapshot, rubricValue, remainingMS, actor, projectID, rows,
				reviewed, step, &used, &consumed, &since, &worked, attach)
			if err != nil {
				if errors.Is(err, runtimeplatform.ErrWorkDetached) {
					return nil, err
				}
				reason := caseUnfinished
				stopped = &reason
			} else {
				var assessed cstore.PullReview
				if err := deliveryrecords.DecodeJSON(deliveryrecords.JSONValue(result.Review), &assessed); err != nil {
					return nil, err
				}
				review, model = &assessed, result.Model
			}
		}
		attach = ""
		var reviewRevision *cstore.ReviewRevision
		if review != nil {
			reviewRevision = &cstore.ReviewRevision{ProfileID: profile.ID, ProfileRevision: profile.Revision, Model: model}
			if used != nil && used.Model != reviewRevision.Model {
				reason := caseModels
				stopped = &reason
			}
			if used == nil {
				used = reviewRevision
			}
		}
		// A case carries no request scenarios, so its changed behavior is taken as executed: the validation then
		// judges the fast lanes and the other perspectives exactly as a live judgment would. Like a live
		// judgment, a fixed state that cannot be read leaves its perspectives unknown instead of no outcome.
		assumed := true
		facts, err := a.facts(ctx, project, remote, policy.Value.Rubric, nil, review,
			cstore.TierFactsBehaviors{ScenarioIDS: []string{}, Covered: false, Assumed: &assumed}, true, []string{})
		if err != nil {
			return nil, err
		}
		judgment := reviewtier.JudgeTier(&cstore.PullTierBasis{
			Rubric: &cstore.ActiveRubric{ID: policy.Value.ID, Revision: policy.Value.Revision, Rubric: *policy.Value.Rubric,
				ValidatedReview: reviewRevision},
			Review:     reviewRevision,
			Facts:      facts,
			Assessment: review,
			Stopped:    stopped,
		}, nil)
		*rows = append(*rows, cstore.TierValidationRow{
			ExampleID: example.ID,
			Expected:  *example.Tier,
			Judged:    judgment.Judged,
			Outcome:   reviewtier.ValidationOutcome(&judgment, *example.Tier),
			Reasons:   judgment.Reasons,
		})
		if worked != nil {
			consumed = append(consumed, *worked)
		}
		// An under-tier bars the revision for good, so the validation ends with it and records it at once,
		// whatever else changed meanwhile: no later case, concurrent validation or lost access can drop it.
		if (*rows)[len(*rows)-1].Outcome == cstore.Under {
			return a.keepUnderTier(ctx, actor, projectID, id, revision, *rows, used)
		}
		if step != nil {
			if err := step.Record(ctx, ValidationProgress{Rows: slices.Clone(*rows), Used: used, Consumed: slices.Clone(consumed)}); err != nil {
				return nil, err
			}
		}
		// The case's outcome is recorded: its review rounds go to the validation's agent trace.
		a.traceReviews(ctx, ref, exampleIDs, reviewed)
	}
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return nil, err
	}
	var validated *Policy
	err = c.Write(ctx, actor.ID, projectID, "policy.validated", id, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		current, err := deliveryrecords.Require[cstore.Policy](ctx, c, "policies", id)
		if err != nil {
			return err
		}
		if err := check(current.Value.Revision == revision, domain.Conflict); err != nil {
			return err
		}
		record, err := a.underTierRecord(ctx, projectID)
		if err != nil {
			return err
		}
		if err := reviewdomain.Revalidation(storedJSON(current.Object), exampleIDs, record); err != nil {
			return err
		}
		now, err := a.validationContext(ctx, projectID, current, exampleIDs)
		if err != nil {
			return err
		}
		if err := check(now == context_, domain.Conflict); err != nil {
			return err
		}
		written := make([]any, len(*rows))
		unknown := false
		for i := range *rows {
			written[i] = rowObject(&(*rows)[i])
			unknown = unknown || (*rows)[i].Outcome == cstore.TierValidationRowOutcomeUnknown
		}
		var unknownCases, validatedReview any
		if unknown {
			unknownCases = deliveryrecords.StringValues(exampleIDs)
		}
		if used != nil {
			validatedReview = revisionObject(used)
		}
		validated, err = deliveryrecords.Put[cstore.Policy](ctx, c, "policies", current.Object.Clone().
			Set("validation", written).
			Set("underTier", false).
			Set("underCases", []any{}).
			Set("unknownCases", unknownCases).
			Set("validatedReview", validatedReview).
			Set("validatedRulesDigest", hash(orNull(deliveryrecords.Member(current.Object, "rubric")))).
			Set("validatedContext", context_).
			Set("updatedAt", c.Now()), revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	return validated, nil
}

// assessCase runs the isolated review of one validation case's fixed state, as the TypeScript validation's
// assess call: the ontology input it reads, the lifecycle that records the case's execution on the step
// before it is sent, and the deadline. A failure reading the ontology input fails the review like the runner's.
func (a *Automation) assessCase(ctx context.Context, project *cstore.Project, remote *cstore.RemotePull, snapshot *rt.RuntimeSnapshot,
	rubric any, remainingMS float64, actor *cstore.User, projectID string, rows *[]cstore.TierValidationRow,
	reviewed *[]runtimeplatform.ModelCallRound, step *ValidationStep, used **cstore.ReviewRevision, consumed *[]string, since *float64,
	worked **string, attach string) (*rt.RuntimeReviewResult, error) {
	c := a.ctx
	state, err := a.ontologyState(ctx, project, remote)
	if err != nil {
		return nil, err
	}
	var ontology any
	if state.input != nil {
		ontology = state.input
	}
	input := jsjson.Obj("snapshot", deliveryrecords.JSONValue(snapshot), "pull", deliveryrecords.JSONValue(deliveryhandler.ReviewedPull(remote)),
		"rubric", rubric, "ontology", ontology, "request", nil, "behaviors", []any{},
		"remainingMs", remainingMS, "scope", jsjson.Obj("projectId", projectID, "actorId", actor.ID, "runId", nil))
	lifecycle := &runtimeplatform.Lifecycle{
		Waiting: func(context.Context) error { return nil },
		// The case's review execution is recorded before it is sent, so a later pass follows it.
		Started: func(ctx context.Context, workID string) (float64, error) {
			if step == nil {
				return remainingMS, nil
			}
			*worked = nil
			if workID != "" {
				id := workID
				*worked = &id
			}
			*since = float64(c.Now())
			at := *since
			if err := step.Record(ctx, ValidationProgress{Rows: slices.Clone(*rows), Used: *used, WorkID: *worked, Since: &at,
				Consumed: slices.Clone(*consumed)}); err != nil {
				return 0, err
			}
			return reviewdomain.ValidationDeadlineMS, nil
		},
		ModelCalls: func(round runtimeplatform.ModelCallRound) { *reviewed = append(*reviewed, round) },
		Attach:     attach,
	}
	if step != nil && step.Detach != nil {
		lifecycle.Detach = step.Detach
	}
	assessCtx, cancel := context.WithTimeout(ctx, time.Duration(remainingMS*float64(time.Millisecond)))
	defer cancel()
	return c.Runner.Assess(assessCtx, input, lifecycle)
}

// keepUnderTier records the under-tier a validation of the revision just judged, with no check of what changed
// since it began, since the record only ever restricts the revision: it is barred, its case joins every later
// validation of the project, and its content never activates. When no one else wrote the revision meanwhile,
// the cases judged so far become its validation result. The record takes effect in the same write: an active
// revision that is this one (activated while the validation ran) or holds its content is paused, and every
// open pull request is judged again. Like an administrator's pause, a pause made here then cancels the
// provider merge queues Milo started on the judgments it cleared, under an administrator's authority, before
// the validation answers; a cancellation that fails keeps the pause and is made by the project's next pass,
// which cancels a queued merge whose judgment no longer stands.
func (a *Automation) keepUnderTier(ctx context.Context, actor *cstore.User, projectID, id string, revision float64,
	rows []cstore.TierValidationRow, used *cstore.ReviewRevision) (*Policy, error) {
	c := a.ctx
	under := []string{}
	for _, row := range rows {
		if row.Outcome == cstore.Under {
			under = append(under, row.ExampleID)
		}
	}
	paused := false
	kept, err := a.keep(ctx, actor, projectID, id, "policy.validated", func(current *Policy) *jsjson.Object {
		next := current.Object.Clone()
		if current.Value.Revision == revision {
			written := make([]any, len(rows))
			for i := range rows {
				written[i] = rowObject(&rows[i])
			}
			var validatedReview any
			if used != nil {
				validatedReview = revisionObject(used)
			}
			next.Set("validation", written).Set("validatedReview", validatedReview)
		}
		return next.Set("underTier", true).Set("underCases", deliveryrecords.StringValues(deliveryrecords.Unique(append(slices.Clone(current.Value.UnderCases), under...))))
	}, func(ctx context.Context, barred *Policy) (*Policy, error) {
		result, wasPaused, err := a.pauseBarred(ctx, actor, projectID, barred)
		paused = wasPaused
		return result, err
	})
	if err != nil {
		return nil, err
	}
	if err := check(kept != nil, domain.NotFound); err != nil {
		return nil, err
	}
	if paused {
		// The project's next pass cancels a queued merge whose judgment no longer stands.
		func() {
			role, err := c.Role(ctx, actor.ID, projectID)
			admin := actor
			if err != nil || role != cstore.Admin {
				if admin, err = c.Administrator(ctx, projectID); err != nil {
					return
				}
			}
			if admin != nil {
				_ = a.StopQueued(ctx, admin, projectID, nil)
			}
		}()
	}
	return kept, nil
}

// pauseBarred pauses, inside the write that barred a revision, the project's active revision when it is that
// revision or holds its content, and clears every open judgment so it is judged again without it. Answers the
// barred revision as the write leaves it and whether an active revision was paused.
func (a *Automation) pauseBarred(ctx context.Context, actor *cstore.User, projectID string, barred *Policy) (*Policy, bool, error) {
	c := a.ctx
	content := reviewdomain.RubricContent(rubricJSON(barred.Object))
	result := barred
	paused := false
	policies, err := listRecords[cstore.Policy](ctx, c, "policies", projectID)
	if err != nil {
		return nil, false, err
	}
	for _, policy := range policies {
		if policy.Value.Status != cstore.PolicyStatusActive || reviewdomain.RubricContent(rubricJSON(policy.Object)) != content {
			continue
		}
		stored, err := deliveryrecords.Put[cstore.Policy](ctx, c, "policies",
			policy.Object.Clone().Set("status", string(cstore.PolicyStatusPaused)).Set("updatedAt", c.Now()), policy.Value.Revision)
		if err != nil {
			return nil, false, err
		}
		if err := c.Store.Audit(ctx, projectID, actor.ID, "policy.under_tier_paused", policy.Value.ID, c.Now()); err != nil {
			return nil, false, err
		}
		if err := a.invalidate(ctx, projectID); err != nil {
			return nil, false, err
		}
		paused = true
		if policy.Value.ID == barred.Value.ID {
			result = stored
		}
	}
	return result, paused, nil
}

// rubricJSON is a policy record's rubric as stored, nil for none.
func rubricJSON(policy *jsjson.Object) json.RawMessage {
	rubric := deliveryrecords.Member(policy, "rubric")
	if _, undefined := rubric.(jsjson.Undefined); undefined {
		return nil
	}
	return json.RawMessage(jsjson.MustStringify(rubric))
}

// keepUnknown keeps the unknown outcomes of a validation that ended without its result: the revision's next
// validation includes every case this one judged. Cases it never judged bind nothing. Writes nothing when the
// revision already holds them.
func (a *Automation) keepUnknown(ctx context.Context, actor *cstore.User, projectID, id string, rows []cstore.TierValidationRow) error {
	if !slices.ContainsFunc(rows, func(row cstore.TierValidationRow) bool {
		return row.Outcome == cstore.TierValidationRowOutcomeUnknown
	}) {
		return nil
	}
	_, err := a.keep(ctx, actor, projectID, id, "policy.unknown_kept", func(current *Policy) *jsjson.Object {
		earlier, _ := current.Value.UnknownCases.Get()
		judged := []string{}
		for _, row := range rows {
			if !slices.Contains(earlier, row.ExampleID) {
				judged = append(judged, row.ExampleID)
			}
		}
		if len(judged) == 0 {
			return nil
		}
		return current.Object.Clone().Set("unknownCases", deliveryrecords.StringValues(append(slices.Clone(earlier), judged...)))
	}, nil)
	return err
}

// keep writes evidence a validation judged onto the revision under the store's control fence only: it never
// widens what the revision may do, so neither the actor's current access nor the reviewed revision matters.
// change answers the next record from the stored one (nil writes nothing); then (nil for none) runs in the
// same write with the stored revision and answers it as the write leaves it. Answers nil when the project has
// no such revision.
func (a *Automation) keep(ctx context.Context, actor *cstore.User, projectID, id, action string, change func(current *Policy) *jsjson.Object,
	then func(ctx context.Context, stored *Policy) (*Policy, error)) (*Policy, error) {
	c := a.ctx
	var kept *Policy
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		if err := c.CheckControl(ctx); err != nil {
			return err
		}
		current, err := deliveryrecords.Get[cstore.Policy](ctx, c, "policies", id)
		if err != nil {
			return err
		}
		if current == nil || current.Value.ProjectID != projectID {
			kept = nil
			return nil
		}
		next := change(current)
		if next == nil {
			kept = current
			return nil
		}
		stored, err := deliveryrecords.Put[cstore.Policy](ctx, c, "policies", next.Set("updatedAt", c.Now()), current.Value.Revision)
		if err != nil {
			return err
		}
		if err := c.Store.Audit(ctx, projectID, actor.ID, action, id, c.Now()); err != nil {
			return err
		}
		if then != nil {
			stored, err = then(ctx, stored)
			if err != nil {
				return err
			}
		}
		kept = stored
		return nil
	})
	if err != nil {
		return nil, err
	}
	return kept, nil
}

// underTierRecord is the project's under-tier record: every case a validation of any of its revisions judged
// under, and the content of each revision that recorded one.
func (a *Automation) underTierRecord(ctx context.Context, projectID string) (reviewdomain.UnderTierRecord, error) {
	policies, err := listRecords[cstore.Policy](ctx, a.ctx, "policies", projectID)
	if err != nil {
		return reviewdomain.UnderTierRecord{}, err
	}
	cases, contents := []string{}, []string{}
	for _, policy := range policies {
		if policy.Value.UnderTier == nil || !*policy.Value.UnderTier {
			continue
		}
		cases = append(cases, policy.Value.UnderCases...)
		contents = append(contents, reviewdomain.RubricContent(rubricJSON(policy.Object)))
	}
	return reviewdomain.UnderTierRecord{Cases: deliveryrecords.Unique(cases), Contents: deliveryrecords.Unique(contents)}, nil
}

// invalidate voids, with a rubric revision's activation, pause or archive, the judgment of every open pull
// request of the project, which is reviewed again. On CodeCommit the judged rule of each such head is voided
// with it (voidedRuleHeadSha), so the next control pass holds the head until it is judged again; the provider
// display of the voided tier is withdrawn by that pass as well (see Voided).
func (a *Automation) invalidate(ctx context.Context, projectID string) error {
	c := a.ctx
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return err
	}
	codecommit := project.Connection.Provider == cstore.Codecommit
	pulls, err := listRecords[cstore.PullsClass](ctx, c, "pulls", projectID)
	if err != nil {
		return err
	}
	for _, pull := range pulls {
		if pull.Value.Remote.State != cstore.Open || !jsjson.Truthy(deliveryrecords.Member(pull.Object, "tierJudgment")) {
			continue
		}
		next := pull.Object.Clone().Set("tierJudgment", nil).Set("tierBasis", nil)
		if codecommit {
			next.Set("voidedRuleHeadSha", pull.Value.Remote.HeadSHA)
		}
		next.Set("mergeState", string(cstore.Blocked)).Set("mergeReasons", []any{rubricChanged}).Set("updatedAt", c.Now())
		if _, err := deliveryrecords.Put[cstore.PullsClass](ctx, c, "pulls", next, pull.Value.Revision); err != nil {
			return err
		}
	}
	return nil
}

// validationContext is the digest of what a validation of the policy rests on: the project's basis, profile,
// baseline and ontology revisions, the rubric as the policy stores it, and the training and validation examples
// (validationIDs, nil for the cases of the policy's validation rows) at their revisions, heads, targets and
// tiers. It is the TypeScript server's digest of the same records.
func (a *Automation) validationContext(ctx context.Context, projectID string, policy *Policy, validationIDs []string) (string, error) {
	c := a.ctx
	if validationIDs == nil {
		validationIDs = []string{}
		for _, row := range policy.Value.Validation {
			validationIDs = append(validationIDs, row.ExampleID)
		}
	}
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", projectID)
	if err != nil {
		return "", err
	}
	var baseline *cstore.Baseline
	if project.BaselineID != nil && *project.BaselineID != "" {
		if baseline, err = get[cstore.Baseline](ctx, c, "baselines", *project.BaselineID); err != nil {
			return "", err
		}
	}
	var ontology *cstore.Ontology
	if baseline != nil && baseline.OntologyID != nil && *baseline.OntologyID != "" {
		if ontology, err = get[cstore.Ontology](ctx, c, "ontologies", *baseline.OntologyID); err != nil {
			return "", err
		}
	}
	profile, err := deliveryrecords.RequireValue[cstore.Profile](ctx, c, "profiles", project.ProfileID)
	if err != nil {
		return "", err
	}
	ids := deliveryrecords.Unique(append(slices.Clone(policy.Value.TrainingIDS), validationIDs...))
	js.SortUTF16(ids)
	examples := []any{}
	for _, id := range ids {
		example, err := deliveryrecords.RequireValue[cstore.Example](ctx, c, "examples", id)
		if err != nil {
			return "", err
		}
		var tier any
		if example.Tier != nil {
			tier = string(*example.Tier)
		}
		examples = append(examples, jsjson.Obj("id", id, "revision", example.Revision, "head", example.Remote.HeadSHA,
			"base", example.Remote.BaseSHA, "tier", tier))
	}
	basis, err := c.Basis(ctx, project, nil)
	if err != nil {
		return "", err
	}
	var baselineRef, ontologyRef any
	if baseline != nil {
		baselineRef = jsjson.Obj("revision", baseline.Revision, "status", string(baseline.Status))
	}
	if ontology != nil {
		ontologyRef = jsjson.Obj("revision", ontology.Revision, "status", string(ontology.Status))
	}
	return hash(jsjson.Obj("basis", basis, "profile", jsjson.Obj("id", profile.ID, "revision", profile.Revision),
		"baseline", baselineRef, "ontology", ontologyRef, "rubric", orNull(deliveryrecords.Member(policy.Object, "rubric")),
		"examples", examples)), nil
}
