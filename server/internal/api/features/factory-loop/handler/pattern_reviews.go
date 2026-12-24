package factoryloophandler

import (
	"context"
	"encoding/json"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/cause"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// patternMinutesMax is the longest allowance an administrator gives one pattern review or revision, in minutes.
const patternMinutesMax = 480

// PatternGroup is one execution-method cause and the findings of it no improvement holds: how many distinct
// logical requests found it, and whether that makes it ready for a pattern review.
type PatternGroup struct {
	Cause    cstore.Cause
	Requests int
	Ready    bool
	Findings []factoryloopdomain.PatternFinding
}

// findingObject is a pattern finding as evidence and answers hold it: reviewId, findingId, requestId, cause,
// summary.
func findingObject(finding factoryloopdomain.PatternFinding) *jsjson.Object {
	return jsjson.Obj("reviewId", finding.ReviewID, "findingId", finding.FindingID, "requestId", finding.RequestID,
		"cause", string(finding.Cause), "summary", finding.Summary)
}

func findingObjects(findings []factoryloopdomain.PatternFinding) []any {
	out := make([]any, len(findings))
	for i, finding := range findings {
		out[i] = findingObject(finding)
	}
	return out
}

// Object is the group as the API answers it: cause, requests, ready, findings.
func (g PatternGroup) Object() *jsjson.Object {
	return jsjson.Obj("cause", string(g.Cause), "requests", float64(g.Requests), "ready", g.Ready, "findings", findingObjects(g.Findings))
}

// exclusionObject is a finding left out of the pattern groups as answers and periods hold it: reviewId,
// findingId, requestId, cause, reason.
func exclusionObject(item factoryloopdomain.PatternExclusion) *jsjson.Object {
	return jsjson.Obj("reviewId", item.ReviewID, "findingId", item.FindingID, "requestId", item.RequestID,
		"cause", string(item.Cause), "reason", item.Reason)
}

// PatternFindingSet is the pattern groups and every request review finding left out of them, with why.
type PatternFindingSet struct {
	Groups   []PatternGroup
	Excluded []factoryloopdomain.PatternExclusion
}

// Object is the set as the API answers it: groups, excluded.
func (s PatternFindingSet) Object() *jsjson.Object {
	groups := make([]any, len(s.Groups))
	for i, group := range s.Groups {
		groups[i] = group.Object()
	}
	excluded := make([]any, len(s.Excluded))
	for i, item := range s.Excluded {
		excluded[i] = exclusionObject(item)
	}
	return jsjson.Obj("groups", groups, "excluded", excluded)
}

// Patterns are the execution-method causes and the distinct logical requests whose reviews found them,
// counting only findings no pattern review in progress, open batch or activated batch groups. A cause becomes
// ready for a pattern review once it recurs in at least cause.PatternMinRequests different requests.
func (e *Evolutions) Patterns(ctx context.Context, actor *cstore.User, projectID string) ([]PatternGroup, error) {
	set, err := e.PatternFindings(ctx, actor, projectID)
	return set.Groups, err
}

// PatternFindings are the pattern groups of a viewer's project, together with every request review finding
// left out of them and why: a cause whose remedy is not the execution method, or a finding an improvement in
// progress or activated already holds: a pattern review in progress or waiting for its batch, or a point of an
// open or activated batch that answers its cause (see ImprovementProgress). Groups come in the order their
// cause was first found.
func (e *Evolutions) PatternFindings(ctx context.Context, actor *cstore.User, projectID string) (PatternFindingSet, error) {
	c := e.ctx
	if _, err := c.Project(ctx, actor.ID, projectID, cstore.Viewer); err != nil {
		return PatternFindingSet{}, err
	}
	// Findings a pattern review or a batch's point already holds do not make a new pattern.
	progress, err := ImprovementProgress(ctx, c, projectID)
	if err != nil {
		return PatternFindingSet{}, err
	}
	type group struct {
		logicalKeys []string
		findings    []factoryloopdomain.PatternFinding
	}
	var order []cstore.Cause
	groups := map[cstore.Cause]*group{}
	set := PatternFindingSet{Groups: []PatternGroup{}, Excluded: []factoryloopdomain.PatternExclusion{}}
	reviews, err := listed[cstore.Review](ctx, c.Store, "reviews", &projectID)
	if err != nil {
		return PatternFindingSet{}, err
	}
	for _, review := range reviews {
		if review.Kind == cstore.Pattern || review.Assessment == nil || textOf(review.RequestID) == "" {
			continue
		}
		request, err := stored[cstore.WorkRequest](ctx, c.Store, "requests", *review.RequestID)
		if err != nil {
			return PatternFindingSet{}, err
		}
		if request == nil {
			continue
		}
		for _, finding := range review.Assessment.Findings {
			assigned := cstore.Incidental
			if finding.Cause != nil {
				assigned = *finding.Cause
			}
			found := factoryloopdomain.PatternExclusion{ReviewID: review.ID, FindingID: finding.ID, RequestID: request.ID, Cause: assigned}
			if !slices.Contains(cause.PatternCauses, assigned) {
				reason, ok := factoryloopdomain.ExclusionReasons[assigned]
				if !ok {
					reason = factoryloopdomain.ExclusionReasons[cstore.Incidental]
				}
				found.Reason = reason
				set.Excluded = append(set.Excluded, found)
				continue
			}
			if holder := progress.Holder(review.ID + ":" + finding.ID); holder != NoImprovement {
				switch holder {
				case BatchOpen:
					found.Reason = factoryloopdomain.HeldByBatch
				case AdministratorHeld:
					found.Reason = factoryloopdomain.HeldForAdministrator
				default:
					found.Reason = factoryloopdomain.HeldByPattern
				}
				set.Excluded = append(set.Excluded, found)
				continue
			}
			g, ok := groups[assigned]
			if !ok {
				g = &group{}
				groups[assigned] = g
				order = append(order, assigned)
			}
			if !slices.Contains(g.logicalKeys, request.LogicalKey) {
				g.logicalKeys = append(g.logicalKeys, request.LogicalKey)
			}
			g.findings = append(g.findings, factoryloopdomain.PatternFinding{ReviewID: review.ID, FindingID: finding.ID,
				RequestID: request.ID, Cause: assigned, Summary: finding.Summary})
		}
	}
	for _, assigned := range order {
		g := groups[assigned]
		set.Groups = append(set.Groups, PatternGroup{Cause: assigned, Requests: len(g.logicalKeys),
			Ready: len(g.logicalKeys) >= cause.PatternMinRequests, Findings: g.findings})
	}
	return set, nil
}

// PatternReviewID is the identity of a pattern review: exactly the findings of every cause it groups.
func PatternReviewID(projectID string, groups []PatternGroup) string {
	var keys []string
	for _, group := range groups {
		for _, item := range group.Findings {
			keys = append(keys, string(item.Cause)+":"+item.ReviewID+":"+item.FindingID)
		}
	}
	js.SortUTF16(keys)
	return platform.Hash(jsjson.Obj("pattern", projectID, "findings", stringList(keys)))
}

// StartPattern starts the pattern review of every cause that is ready now, under the administrator's finite
// allowance (activeMinutes, 1 to 480), and answers its review run as the runs service queued it. One review
// groups the findings of all those causes, each with its cause, so their improvement points become one batch;
// it may propose only profile changes, one per cause, and nothing it returns is adopted without the batch's
// comparison and an administrator. Its evidence names the grouped causes that need a check (see
// CheckRequiredCauses). With no ready cause it is not_ready; the same findings make the same review,
// which is not stored again.
func (e *Evolutions) StartPattern(ctx context.Context, actor *cstore.User, projectID string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := strictInput(raw, "activeMinutes")
	if err != nil {
		return nil, err
	}
	minutes, err := positiveInteger(input, "activeMinutes", patternMinutesMax, false)
	if err != nil {
		return nil, err
	}
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := c.Active(project); err != nil {
		return nil, err
	}
	all, err := e.Patterns(ctx, actor, projectID)
	if err != nil {
		return nil, err
	}
	var ready []PatternGroup
	for _, group := range all {
		if group.Ready {
			ready = append(ready, group)
		}
	}
	if err := invariant(len(ready) > 0, domain.NotReady); err != nil {
		return nil, err
	}
	causes := []any{}
	var findings []factoryloopdomain.PatternFinding
	for _, group := range ready {
		causes = append(causes, string(group.Cause))
		findings = append(findings, group.Findings...)
	}
	sessions := []any{}
	var sessionRuns []string
	observations := []any{}
	for _, finding := range findings {
		source, err := requiredRaw[cstore.Review](ctx, c.Store, "reviews", finding.ReviewID)
		if err != nil {
			return nil, err
		}
		evidence, _ := source.Object.Object("evidence")
		stored := objects(member(evidence, "sessions"))
		for i, session := range source.Value.Evidence.Sessions {
			if !slices.Contains(sessionRuns, session.RunID) {
				sessionRuns = append(sessionRuns, session.RunID)
				sessions = append(sessions, stored[i])
			}
		}
		value := string(jsjson.MustStringify(jsjson.Obj("cause", string(finding.Cause), "requestId", finding.RequestID, "summary", finding.Summary)))
		last := source.Value.Evidence.Sessions[len(source.Value.Evidence.Sessions)-1]
		observations = append(observations, jsjson.Obj(
			"id", platform.Hash([]any{"pattern-finding", finding.ReviewID, finding.FindingID}),
			"runId", last.RunID, "kind", "finding", "value", value, "digest", platform.Hash(value)))
	}
	// A grouped cause a guidance sentence no longer answers needs a check, or the administrator.
	escalated, err := CheckRequiredCauses(ctx, c, projectID)
	if err != nil {
		return nil, err
	}
	pattern := jsjson.Obj("causes", causes, "findings", findingObjects(findings))
	required := []any{}
	for _, group := range ready {
		if slices.Contains(escalated, group.Cause) {
			required = append(required, string(group.Cause))
		}
	}
	if len(required) > 0 {
		pattern.Set("checkRequiredCauses", required)
	}
	id := PatternReviewID(projectID, ready)
	evidence := jsjson.Obj("reviewId", id, "kind", "pattern",
		"pattern", pattern,
		"iterationId", id, "requestId", nil, "ontologyEnabled", project.OntologyEnabled, "sessions", sessions,
		"observations", observations, "scenarios", []any{}, "missing", []any{})
	var review entry[cstore.Review]
	err = c.Write(ctx, actor.ID, projectID, "review.pattern", id, func(ctx context.Context) error {
		current, err := storedRaw[cstore.Review](ctx, c.Store, "reviews", id)
		if err != nil || current.Value != nil {
			review = current
			return err
		}
		entity, err := c.Entity(projectID, id)
		if err != nil {
			return err
		}
		object := entity.Object().Set("kind", "pattern").
			Set("budget", jsjson.Obj("id", id, "limits", jsjson.Obj("activeMs", *minutes*60_000, "rounds", 1.0))).
			Set("iterationId", id).Set("requestId", nil).Set("generation", 1.0).Set("evidence", evidence).
			Set("evidenceDigest", e.ports.Review.EvidenceDigest(evidence)).Set("status", "pending").Set("reason", nil).
			Set("runId", nil).Set("requestedFromRevision", nil).Set("assessment", nil).Set("previousRevision", nil)
		review, err = put[cstore.Review](ctx, c.Store, "reviews", object, 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return e.RequestReview(ctx, actor, projectID, review.Value.ID, review.Value.Revision)
}

// RequestReview queues the review of the revision once its admission passes (see ReviewRules), and answers the
// review run as the runs service queued it.
func (e *Evolutions) RequestReview(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error) {
	c := e.ctx
	owned, err := requireOwned[cstore.Review](ctx, c.Store, "reviews", id, projectID)
	if err != nil {
		return nil, err
	}
	review := owned.Value
	if err := e.ports.Review.AssertReviewAdmission(ctx, c, actor.ID, review); err != nil {
		return nil, err
	}
	return e.ports.Runs.Enqueue(ctx, actor, projectID, cstore.TaskKindReview, review.RequestID, ReviewWork{ReviewID: id, ReviewRevision: revision})
}

// generatedKinds are the candidate jobs a reviewed revision may generate.
var generatedKinds = []string{"baseline", "ontology", "analysis", "decision"}

// Generate queues the candidate job of the kind (baseline, ontology, analysis or decision) for the reviewed
// revision of a review, and answers it. Repeated delivery of the same reviewed revision recovers its candidate
// job; explicit re-review creates a new revision. A revision other than the review's current one, or a review
// without its assessment, is a conflict.
func (e *Evolutions) Generate(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (json.RawMessage, error) {
	c := e.ctx
	input, err := strictInput(raw, "revision", "kind")
	if err != nil {
		return nil, err
	}
	revision, err := positiveInteger(input, "revision", 0, false)
	if err != nil {
		return nil, err
	}
	kind, _ := input.String("kind")
	if !slices.Contains(generatedKinds, kind) {
		return nil, invalid()
	}
	owned, err := requireOwned[cstore.Review](ctx, c.Store, "reviews", id, projectID)
	if err != nil {
		return nil, err
	}
	review := owned.Value
	if err := e.ports.Review.AssertReviewAdmission(ctx, c, actor.ID, review); err != nil {
		return nil, err
	}
	if err := invariant(review.Revision == *revision && review.Assessment != nil, domain.Conflict); err != nil {
		return nil, err
	}
	runs, err := c.Store.List(ctx, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	for _, raw := range runs {
		run, err := decoded[cstore.RunsClass]("runs", raw)
		if err != nil {
			return nil, err
		}
		if string(run.Kind) == kind && textOf(run.ReviewID) == id && run.ReviewRevision != nil && *run.ReviewRevision == *revision {
			return raw, nil
		}
	}
	return e.ports.Runs.Enqueue(ctx, actor, projectID, cstore.TaskKind(kind), review.RequestID, ReviewWork{ReviewID: id, ReviewRevision: *revision})
}
