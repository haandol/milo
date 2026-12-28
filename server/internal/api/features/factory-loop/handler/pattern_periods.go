package factoryloophandler

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"math"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/cause"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// checkMS is how often at most the schedule is checked; a slot runs at the first check after it.
const checkMS = 60_000

// reviewNotStarted is why a period's request review did not start, when the refusal is not Milo's own.
const reviewNotStarted = "리뷰를 시작하지 못했습니다."

// endedRequestStates are the states of a request whose work ended.
var endedRequestStates = []cstore.WorkRequestState{cstore.WorkRequestStateCancelled, cstore.WorkRequestStateNoChange, cstore.WorkRequestStateDone}

// PatternPeriods are the pattern review on an administrator's schedule, or started by an administrator at
// once. Each period records the time since the previous one: the requests whose work ended in it, how their
// findings were evaluated, and what came of it. Every recurring cause goes into one pattern review under the
// period's allowance and the administrator's authority, so a period yields at most one improvement batch; with
// no recurring cause, or while an earlier improvement is still in progress, no pattern review starts and the
// findings carry over.
type PatternPeriods struct {
	ctx          *platform.Context
	evolutions   *Evolutions
	improvements *Improvements
	// CheckedAt is when this process last checked the schedule (milliseconds since the epoch); a new value
	// starts at minus infinity, so the first control pass checks it.
	CheckedAt float64
}

// NewPatternPeriods returns the pattern periods of the context; improvements may be nil, leaving batches alone.
func NewPatternPeriods(c *platform.Context, evolutions *Evolutions, improvements *Improvements) *PatternPeriods {
	return &PatternPeriods{ctx: c, evolutions: evolutions, improvements: improvements, CheckedAt: math.Inf(-1)}
}

// latestPeriod is the period that ended last, which a new one starts from; nil without one.
func latestPeriod(periods []entry[cstore.PatternPeriod]) *entry[cstore.PatternPeriod] {
	var latest *entry[cstore.PatternPeriod]
	for i := range periods {
		if latest == nil || periods[i].Value.To > latest.Value.To {
			latest = &periods[i]
		}
	}
	return latest
}

// Start is an administrator starting a pattern review now, apart from the schedule: a period ending now opens
// and evaluates the requests ended since the previous period, exactly like a scheduled one, under the active
// factory loop definition's allowance. While a period still evaluates, that period is answered instead of a
// second one. raw must be an empty object (nil and a request without a body stand for one).
func (p *PatternPeriods) Start(ctx context.Context, actor *cstore.User, projectID string, raw any) (json.RawMessage, error) {
	c := p.ctx
	if _, absent := raw.(jsjson.Undefined); raw != nil && !absent {
		if _, err := strictInput(raw); err != nil {
			return nil, err
		}
	}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	periods, err := entries[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", &projectID)
	if err != nil {
		return nil, err
	}
	last := latestPeriod(periods)
	if last != nil && last.Value.Outcome == cstore.PatternPeriodOutcomeEvaluating {
		return jsjson.MustStringify(last.Object), nil
	}
	slot := float64(c.Now())
	if last != nil {
		slot = math.Max(slot, last.Value.To+1)
	} else {
		slot = math.Max(slot, 1)
	}
	id, err := p.open(ctx, project, last, slot, actor)
	if err != nil {
		return nil, err
	}
	return c.Store.Require(ctx, "patternPeriods", id)
}

// List are the recorded periods of a viewer's project, newest first.
func (p *PatternPeriods) List(ctx context.Context, actor *cstore.User, projectID string) ([]json.RawMessage, error) {
	c := p.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	periods, err := entries[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", &projectID)
	if err != nil {
		return nil, err
	}
	slices.SortStableFunc(periods, func(a, b entry[cstore.PatternPeriod]) int { return cmp.Compare(b.Value.To, a.Value.To) })
	out := make([]json.RawMessage, len(periods))
	for i, period := range periods {
		out[i] = jsjson.MustStringify(period.Object)
	}
	return out, nil
}

// Due advances every project's pattern review on each control pass. A finished pattern review's proposals open
// their batch and a period still evaluating continues at every pass; whether a new slot is due is checked at
// most once a minute, and a new slot opens only after the previous period ended. In every project, a paused or
// disconnected one too, a comparison claim that outlived its lifetime is let go first. A project's failure is
// left for the next pass: a slot is recorded only once it was handled.
func (p *PatternPeriods) Due(ctx context.Context) error {
	c := p.ctx
	now := c.Now()
	slots := float64(now)-p.CheckedAt >= checkMS
	if slots {
		p.CheckedAt = float64(now)
	}
	projects, err := listed[cstore.Project](ctx, c.Store, "projects", nil)
	if err != nil {
		return err
	}
	for _, project := range projects {
		if p.improvements != nil {
			_ = p.improvements.ReleaseOutlivedClaims(ctx, project.ID)
		}
		if project.Status != cstore.ProjectStatusActive {
			continue
		}
		// A finished pattern review's execution-method proposals become one improvement batch, opened here at the
		// next control pass, the one place that starts batches.
		if p.improvements != nil {
			_, _ = p.improvements.StartPending(ctx, project.ID)
		}
		_ = p.due(ctx, project, slots, now)
	}
	return nil
}

func (p *PatternPeriods) due(ctx context.Context, project *cstore.Project, slots bool, now int64) error {
	c := p.ctx
	periods, err := entries[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", &project.ID)
	if err != nil {
		return err
	}
	last := latestPeriod(periods)
	if last != nil && last.Value.Outcome == cstore.PatternPeriodOutcomeEvaluating {
		return p.finish(ctx, project, *last)
	}
	if !slots {
		return nil
	}
	definition, err := ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return err
	}
	schedule := factoryloopdomain.ActiveSchedule(project, definition)
	if schedule == nil {
		return nil
	}
	var lastEnd *int64
	if last != nil {
		to := int64(last.Value.To)
		lastEnd = &to
	}
	slot, err := improvement.ReviewDue(*schedule, lastEnd, now)
	if err != nil || slot == nil {
		return err
	}
	_, err = p.open(ctx, project, last, float64(*slot), nil)
	return err
}

// open opens the period ending at slot: a scheduled one, or one an administrator started (startedBy). Every
// ended request whose review has not run yet is reviewed now, under the administrator's authority, so the period
// evaluates all of them; with none to run, it ends at once.
func (p *PatternPeriods) open(ctx context.Context, project *cstore.Project, last *entry[cstore.PatternPeriod], slot float64,
	startedBy *cstore.User) (string, error) {
	c := p.ctx
	var from *float64
	if last != nil {
		to := last.Value.To
		from = &to
	}
	requestIDs, err := p.endedRequests(ctx, project.ID, from, slot)
	if err != nil {
		return "", err
	}
	admin := startedBy
	if admin == nil {
		if admin, err = c.Administrator(ctx, project.ID); err != nil {
			return "", err
		}
	}
	trigger := "schedule"
	key := jsjson.Obj("patternPeriod", project.ID, "slot", slot)
	if startedBy != nil {
		trigger = "administrator"
		key.Set("trigger", "administrator")
	}
	id := platform.Hash(key)[:36]
	actorID := "system"
	if admin != nil {
		actorID = admin.ID
	}
	var period entry[cstore.PatternPeriod]
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		existing, err := storedRaw[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", id)
		if err != nil || existing.Value != nil {
			period = existing
			return err
		}
		entity, err := c.Entity(project.ID, id)
		if err != nil {
			return err
		}
		object := entity.Object().Set("trigger", trigger).Set("from", numberOr(from)).Set("to", slot).
			Set("requestIds", stringList(requestIDs)).Set("outcome", "evaluating").Set("evaluated", []any{}).
			Set("unevaluated", []any{}).Set("reviewId", nil)
		if period, err = put[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", object, 0); err != nil {
			return err
		}
		return c.Store.Audit(ctx, project.ID, actorID, "pattern.period_opened", id, c.Now())
	})
	if err != nil {
		return "", err
	}
	if err := p.finish(ctx, project, period); err != nil {
		return "", err
	}
	return id, nil
}

// finish ends an evaluating period once none of its reviews is still waiting or running. Its ended requests
// are evaluated even while an earlier improvement is open, so their findings carry over; only a new pattern
// review waits. Recurring causes then start one pattern review under the period's allowance; otherwise no model
// is called and the period records why: nothing to evaluate only when no request ended and no earlier finding
// carries over.
func (p *PatternPeriods) finish(ctx context.Context, project *cstore.Project, period entry[cstore.PatternPeriod]) error {
	c := p.ctx
	admin, err := c.Administrator(ctx, project.ID)
	if err != nil {
		return err
	}
	if admin != nil {
		open, err := p.evaluate(ctx, admin, project, period)
		if err != nil || open {
			return err
		}
	}
	inProgress := false
	set := PatternFindingSet{}
	if admin != nil {
		progress, err := ImprovementInProgress(ctx, c, project.ID)
		if err != nil {
			return err
		}
		inProgress = progress != NoImprovement
		if set, err = p.evolutions.PatternFindings(ctx, admin, project.ID); err != nil {
			return err
		}
	}
	outcome := "nothing"
	if len(period.Value.RequestIDS) > 0 || len(set.Groups) > 0 {
		outcome = "collected"
	}
	var reviewID any
	// Every pattern review runs under the active factory loop definition's allowance, Milo's default without one.
	definition, err := ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return err
	}
	settings := factoryloopdomain.FactoryLoopSettingsOf(definition)
	allowance := math.Max(1, math.Floor(float64(settings.Limits.ActiveMS)/60_000+0.5))
	switch {
	case admin != nil && inProgress:
		outcome = "waiting"
	case admin != nil:
		// Every cause that recurred goes into one pattern review, so the period yields one batch.
		var ready []PatternGroup
		for _, group := range set.Groups {
			if group.Ready {
				ready = append(ready, group)
			}
		}
		if len(ready) == 0 {
			break
		}
		// The same findings already reviewed add nothing new; they wait for more evidence.
		reviewed, err := c.Store.Get(ctx, "reviews", PatternReviewID(project.ID, ready))
		if err != nil {
			return err
		}
		if reviewed != nil {
			break
		}
		raw, err := p.evolutions.StartPattern(ctx, admin, project.ID, jsjson.Obj("activeMinutes", allowance))
		if err != nil {
			return err
		}
		run, err := record(raw)
		if err != nil {
			return err
		}
		outcome = "started"
		if id, ok := run.String("reviewId"); ok {
			reviewID = id
		}
	}
	recurrences, err := p.recurrences(ctx, project.ID)
	if err != nil {
		return err
	}
	evaluationReviews, err := p.evaluationReviews(ctx, project.ID, period.Value.ID)
	if err != nil {
		return err
	}
	// What the pattern left out of the period's own requests, judged before its review started.
	excluded := []any{}
	for _, item := range set.Excluded {
		if slices.Contains(period.Value.RequestIDS, item.RequestID) {
			excluded = append(excluded, exclusionObject(item))
		}
	}
	actorID := "system"
	if admin != nil {
		actorID = admin.ID
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", period.Value.ID)
		if err != nil || current.Value.Outcome != cstore.PatternPeriodOutcomeEvaluating {
			return err
		}
		object := current.Object.Clone().Set("outcome", outcome).Set("reviewId", reviewID).Set("recurrences", recurrences).
			Set("evaluationReviews", evaluationReviews).Set("excluded", excluded).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "patternPeriods", jsjson.MustStringify(object), int64(current.Value.Revision)); err != nil {
			return err
		}
		return c.Store.Audit(ctx, project.ID, actorID, "pattern.period_recorded", period.Value.ID, c.Now())
	})
}

// evaluate runs the next unrun review of each ended request, one at a time per request since a request's
// reviews share its writer, and answers whether the period still has reviews waiting, running or left to run.
// A review that cannot start is recorded with Milo's own refusal text, or a reason without the detail of any
// other failure.
func (p *PatternPeriods) evaluate(ctx context.Context, admin *cstore.User, project *cstore.Project, period entry[cstore.PatternPeriod]) (bool, error) {
	c := p.ctx
	all, err := listed[cstore.Review](ctx, c.Store, "reviews", &project.ID)
	if err != nil {
		return false, err
	}
	var reviews []*cstore.Review
	for _, review := range all {
		if review.Kind != cstore.Pattern && textOf(review.RequestID) != "" && slices.Contains(period.Value.RequestIDS, *review.RequestID) {
			reviews = append(reviews, review)
		}
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &project.ID)
	if err != nil {
		return false, err
	}
	asked := jsjson.NewObject()
	if revisions, ok := period.Object.Object("evaluatedRevisions"); ok {
		asked = revisions.Clone()
	}
	refused := period.Value.Unevaluated
	evaluated := slices.Clone(period.Value.Evaluated)
	var unevaluated []string
	reasons := jsjson.NewObject()
	open, changed := false, false
	for _, requestID := range period.Value.RequestIDS {
		var own []*cstore.Review
		for _, review := range reviews {
			if *review.RequestID == requestID {
				own = append(own, review)
			}
		}
		// A review is open while its run waits or runs; a request's reviews run one at a time.
		running := slices.ContainsFunc(runs, func(run *cstore.RunsClass) bool {
			return run.Kind == cstore.RunKindReview && slices.Contains(factoryloopdomain.Active, run.Status) &&
				(textOf(run.RequestID) == requestID || slices.ContainsFunc(own, func(review *cstore.Review) bool {
					return run.ReviewID != nil && review.ID == *run.ReviewID
				}))
		})
		if running {
			open = true
			continue
		}
		// A pending review not yet asked for, or revised since it was, is evaluated (again).
		var next *cstore.Review
		for _, review := range own {
			before, wasAsked := asked.Number(review.ID)
			if review.Status == cstore.ReviewStatusPending && !slices.Contains(refused, review.ID) && (!wasAsked || review.Revision > before) {
				next = review
				break
			}
		}
		if next == nil {
			continue
		}
		changed, open = true, true
		if _, err := p.evolutions.RequestReview(ctx, admin, project.ID, next.ID, next.Revision); err != nil {
			unevaluated = append(unevaluated, next.ID)
			// Only Milo's own refusal text is kept; anything else is named without its detail.
			reason := reviewNotStarted
			var public *domain.Error
			if errors.As(err, &public) {
				reason = public.Error()
			}
			reasons.Set(next.ID, reason)
			continue
		}
		asked.Set(next.ID, next.Revision)
		if !slices.Contains(evaluated, next.ID) {
			evaluated = append(evaluated, next.ID)
		}
	}
	if !changed {
		return open, nil
	}
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requiredRaw[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", period.Value.ID)
		if err != nil {
			return err
		}
		merged := jsjson.NewObject()
		if earlier, ok := current.Object.Object("unevaluatedReasons"); ok {
			merged = earlier.Clone()
		}
		for _, key := range reasons.Keys() {
			value, _ := reasons.Get(key)
			merged.Set(key, value)
		}
		object := current.Object.Clone().Set("evaluated", stringList(evaluated)).
			Set("unevaluated", append(slices.Clone(elements(current.Object, "unevaluated")), stringList(unevaluated)...)).
			Set("unevaluatedReasons", merged).Set("evaluatedRevisions", asked).Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "patternPeriods", jsjson.MustStringify(object), int64(current.Value.Revision))
		return err
	})
	return open, err
}

// CIPassedFirst reports whether a merged request's required external CI passed on the first head Milo
// published, as its records show: a Milo re-run or CI repair of a head means it did not; a single Milo head
// that was merged and shows every required CI passed means it did. Anything else, such as no required CI, a
// person's commit or a new head for another reason, cannot be established and answers nil.
func CIPassedFirst(pull *cstore.PullsClass, requiredCI []string) *bool {
	if len(requiredCI) == 0 {
		return nil
	}
	if len(pull.CiReruns) > 0 || len(pull.CiRepairs) > 0 {
		passed := false
		return &passed
	}
	heads := pull.PublishedHeads
	if heads == nil {
		heads = []string{}
		if textOf(pull.PublishedHeadSHA) != "" {
			heads = []string{*pull.PublishedHeadSHA}
		}
	}
	passed := true
	for _, name := range requiredCI {
		passed = passed && slices.ContainsFunc(pull.Remote.Checks, func(check cstore.CiCheck) bool {
			return check.Name == name && check.Status == cstore.CiCheckStatusPassed && check.Trusted && check.HeadSHA == pull.Remote.HeadSHA
		})
	}
	if len(heads) == 1 && heads[0] == pull.Remote.HeadSHA && passed {
		return &passed
	}
	return nil
}

// tensionObject is a tension measure as a period records it.
func tensionObject(measure cstore.TensionMeasure) *jsjson.Object {
	return jsjson.Obj("goal", string(measure.Goal), "tension", string(measure.Tension), "ended", measure.Ended,
		"completed", measure.Completed, "completionRate", numberOr(measure.CompletionRate),
		"ciFirstPass", numberOr(measure.CiFirstPass), "tokensPerCompleted", numberOr(measure.TokensPerCompleted),
		"activeMsPerCompleted", numberOr(measure.ActiveMSPerCompleted), "roundsPerCompleted", numberOr(measure.RoundsPerCompleted))
}

// recurrences are how each activated improvement batch has done since its activation: for each of its points,
// the different requests whose reviews of work under the activated definition found that point's cause again,
// and the merged requests of the same-length windows before and after, the one after ending where the batch's
// definition stopped being the active profile. Only a point whose own cause was found again in at least two
// different requests proposes the profile the batch replaced, and only while the batch's definition is still the
// active profile: a batch rolled back or superseded proposes nothing, so the proposal never discards a profile
// selected later. Recurrences of different points never add up.
func (p *PatternPeriods) recurrences(ctx context.Context, projectID string) ([]any, error) {
	c := p.ctx
	now := float64(c.Now())
	project, err := required[cstore.Project](ctx, c.Store, "projects", projectID)
	if err != nil {
		return nil, err
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	evolutions, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	reviews, err := listed[cstore.Review](ctx, c.Store, "reviews", &projectID)
	if err != nil {
		return nil, err
	}
	requests, err := listed[cstore.WorkRequest](ctx, c.Store, "requests", &projectID)
	if err != nil {
		return nil, err
	}
	pulls, err := listed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
	if err != nil {
		return nil, err
	}
	definition, err := ActiveFactoryLoopDefinition(ctx, c.Store, project)
	if err != nil {
		return nil, err
	}
	metrics := factoryloopdomain.LoopMetrics(factoryloopdomain.FactoryLoopSettingsOf(definition).Metrics)
	records := factoryloopdomain.LoopRecords{Runs: values(runs), Requests: values(requests), Pulls: values(pulls)}
	firstPass := func(pull *cstore.PullsClass, run *cstore.RunsClass) *bool {
		return CIPassedFirst(pull, run.Profile.RequiredCi)
	}
	measure := func(from, to float64) *jsjson.Object {
		var rounds []float64
		var passes []bool
		unknown := 0.0
		for _, pull := range pulls {
			if pull.Remote.State != cstore.RemotePullStateMerged || pull.UpdatedAt < from || pull.UpdatedAt >= to {
				continue
			}
			index := slices.IndexFunc(runs, func(run *cstore.RunsClass) bool { return run.ID == pull.RunID })
			if index < 0 || runs[index].Kind != cstore.RunKindChange || textOf(runs[index].RequestID) == "" {
				continue
			}
			run := runs[index]
			rounds = append(rounds, float64(len(run.Attempts)))
			if passed := CIPassedFirst(pull, run.Profile.RequiredCi); passed == nil {
				unknown++
			} else {
				passes = append(passes, *passed)
			}
		}
		var perMerged, firstPassShare any
		if len(rounds) > 0 {
			sum := 0.0
			for _, value := range rounds {
				sum += value
			}
			perMerged = sum / float64(len(rounds))
		}
		if len(passes) > 0 {
			count := 0.0
			for _, passed := range passes {
				if passed {
					count++
				}
			}
			firstPassShare = count / float64(len(passes))
		}
		tension := factoryloopdomain.TensionMeasure(records, from, to, factoryloopdomain.TensionOptions{Metrics: &metrics, Factory: true, FirstPass: firstPass})
		return jsjson.Obj("mergedRequests", float64(len(rounds)), "roundsPerMerged", perMerged, "ciFirstPass", firstPassShare,
			"ciUnknown", unknown, "tension", tensionObject(tension))
	}
	result := []any{}
	byID := requestsByID(requests)
	for _, item := range activatedBatches(runs, evolutions, pulls) {
		batch, evolution, state := item.batch, item.evolution, item.state
		// The windows meet at the activation itself; later records on the bundle do not move them.
		activatedAt := item.at
		// The definition was in effect from its activation until another profile was activated in its place.
		var deactivatedAt *float64
		if batch.Improvement.Deactivated != nil {
			at := batch.Improvement.Deactivated.At
			deactivatedAt = &at
		}
		profileID, hasProfile := activatedProfile(evolution)
		recurring := recurred(batch, evolution, reviews, byID)
		points := []any{}
		rollback := false
		for _, point := range batch.Improvement.Points {
			ids := []string{}
			for _, id := range recurring[point.Cause] {
				ids = append(ids, id)
			}
			js.SortUTF16(ids)
			rollback = rollback || len(ids) >= cause.PatternMinRequests
			points = append(points, jsjson.Obj("pointId", point.ID, "cause", string(point.Cause), "requestIds", stringList(ids)))
		}
		live := state == factoryloopdomain.BatchAdopted && hasProfile && project.ProfileID == profileID
		end := now + 1
		spanEnd := now
		if deactivatedAt != nil {
			end, spanEnd = *deactivatedAt, *deactivatedAt
		}
		span := math.Max(0, spanEnd-activatedAt)
		var rollbackProfileID any
		if live && rollback {
			rollbackProfileID = evolution.Before.ProfileID
		}
		result = append(result, jsjson.Obj("evolutionId", evolution.ID, "state", string(state), "deactivatedAt", numberOr(deactivatedAt),
			"points", points, "rollbackProfileId", rollbackProfileID, "before", measure(activatedAt-span, activatedAt),
			"after", measure(activatedAt, end)))
	}
	return result, nil
}

// activatedProfile is the profile a bundle activates; false when it activates none.
func activatedProfile(evolution *cstore.Evolution) (string, bool) {
	for _, target := range evolution.Targets {
		if target.Kind == cstore.EvolutionTargetKindProfile {
			return target.ID, true
		}
	}
	return "", false
}

// recurred are, for an activated batch and its bundle, the different logical requests whose reviews of work under
// the activated definition found each cause of its points again: by cause, each logical key with a request of it.
// Earlier work reviewed later is no recurrence.
func recurred(batch *cstore.RunsClass, evolution *cstore.Evolution, reviews []*cstore.Review, requests map[string]*cstore.WorkRequest) map[cstore.Cause]map[string]string {
	profileID, hasProfile := activatedProfile(evolution)
	recurring := map[cstore.Cause]map[string]string{}
	for _, point := range batch.Improvement.Points {
		recurring[point.Cause] = map[string]string{}
	}
	for _, review := range reviews {
		if review.Kind == cstore.Pattern || review.Assessment == nil || textOf(review.RequestID) == "" {
			continue
		}
		if !hasProfile || !slices.ContainsFunc(review.Evidence.Sessions, func(session cstore.ReviewSession) bool { return session.Profile.ID == profileID }) {
			continue
		}
		request, ok := requests[*review.RequestID]
		if !ok {
			continue
		}
		for _, finding := range review.Assessment.Findings {
			found := cstore.Incidental
			if finding.Cause != nil {
				found = *finding.Cause
			}
			if requests, ok := recurring[found]; ok {
				requests[request.LogicalKey] = request.ID
			}
		}
	}
	return recurring
}

// evaluationReviews are the evaluation-inaccurate findings of request reviews that no earlier period sent yet,
// each with the kept evaluation cases of its request it concerns: those of the scenarios it names, or all of
// them when it names none. They wait for the administrator's evaluation-case review and never become a batch
// point or a business-model candidate.
func (p *PatternPeriods) evaluationReviews(ctx context.Context, projectID, periodID string) ([]any, error) {
	c := p.ctx
	periods, err := listed[cstore.PatternPeriod](ctx, c.Store, "patternPeriods", &projectID)
	if err != nil {
		return nil, err
	}
	sent := map[string]bool{}
	for _, period := range periods {
		if period.ID == periodID {
			continue
		}
		for _, item := range period.EvaluationReviews {
			sent[item.ReviewID+":"+item.FindingID] = true
		}
	}
	cases, err := listed[cstore.EvaluationCase](ctx, c.Store, "evaluationCases", &projectID)
	if err != nil {
		return nil, err
	}
	reviews, err := listed[cstore.Review](ctx, c.Store, "reviews", &projectID)
	if err != nil {
		return nil, err
	}
	result := []any{}
	for _, review := range reviews {
		if review.Kind == cstore.Pattern || textOf(review.RequestID) == "" || review.Assessment == nil {
			continue
		}
		for _, finding := range review.Assessment.Findings {
			if finding.Cause == nil || *finding.Cause != cstore.EvaluationInaccurate || sent[review.ID+":"+finding.ID] {
				continue
			}
			var own, named []string
			for _, item := range cases {
				if item.RequestID != *review.RequestID {
					continue
				}
				own = append(own, item.ID)
				if slices.Contains(finding.ScenarioIDS, item.Scenario.ID) {
					named = append(named, item.ID)
				}
			}
			ids := own
			if len(finding.ScenarioIDS) > 0 {
				ids = named
			}
			ids = append([]string{}, ids...)
			js.SortUTF16(ids)
			result = append(result, jsjson.Obj("reviewId", review.ID, "findingId", finding.ID, "requestId", *review.RequestID,
				"summary", finding.Summary, "scenarioIds", stringList(finding.ScenarioIDS), "caseIds", stringList(ids)))
		}
	}
	return result, nil
}

// endedRequests are the requests whose work ended within the period (after from, nil for no start, up to to):
// their latest change ended, or the request itself did; sorted.
func (p *PatternPeriods) endedRequests(ctx context.Context, projectID string, from *float64, to float64) ([]string, error) {
	c := p.ctx
	within := func(at float64) bool { return (from == nil || at > *from) && at <= to }
	var ended []string
	add := func(id string) {
		if !slices.Contains(ended, id) {
			ended = append(ended, id)
		}
	}
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	for _, run := range runs {
		if run.Kind == cstore.RunKindChange && textOf(run.RequestID) != "" && run.Benchmark == nil &&
			domain.RunEnded(run.Status) && within(run.UpdatedAt) {
			add(*run.RequestID)
		}
	}
	requests, err := listed[cstore.WorkRequest](ctx, c.Store, "requests", &projectID)
	if err != nil {
		return nil, err
	}
	for _, request := range requests {
		if slices.Contains(endedRequestStates, request.State) && within(request.UpdatedAt) {
			add(request.ID)
		}
	}
	js.SortUTF16(ended)
	return ended, nil
}
