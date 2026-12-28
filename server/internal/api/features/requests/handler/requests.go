package requestshandler

import (
	"context"
	"encoding/json"
	"math"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/requestanswers"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Requests records requests typed into the console and their answers, and reviews and revises their
// decisions.
type Requests struct {
	ctx       *platform.Context
	tickets   TicketReviews
	approvals Approvals
}

// NewRequests is the request service of the context, with the tickets and projects features' rules it calls.
func NewRequests(c *platform.Context, tickets TicketReviews, approvals Approvals) *Requests {
	return &Requests{ctx: c, tickets: tickets, approvals: approvals}
}

// Input checks, as the TypeScript server's schemas make them: a failed check is invalid_input.

func invalid() error { return fail(domain.InvalidInput) }

// strictObject is the input as an object that has no key outside allowed.
func strictObject(raw any, allowed ...string) (*jsjson.Object, bool) {
	object, ok := raw.(*jsjson.Object)
	if !ok || object == nil {
		return nil, false
	}
	for _, key := range object.Keys() {
		if !contains(allowed, key) {
			return nil, false
		}
	}
	return object, true
}

// positiveInteger is a member that is a safe integer above zero.
func positiveInteger(object *jsjson.Object, key string) (float64, bool) {
	value, ok := object.Number(key)
	return value, ok && value > 0 && value == math.Trunc(value) && value <= 1<<53-1
}

// textOf is a value that is a string of min to max code points.
func textOf(value any, min, max int) (string, bool) {
	text, ok := value.(string)
	return text, ok && jsjson.CodePoints(text) >= min && jsjson.CodePoints(text) <= max
}

// textsOf is a value that is a list of strings of min to max code points each.
func textsOf(value any, min, max int) ([]string, bool) {
	list, ok := value.([]any)
	if !ok {
		return nil, false
	}
	texts := make([]string, len(list))
	for i, item := range list {
		if texts[i], ok = textOf(item, min, max); !ok {
			return nil, false
		}
	}
	return texts, true
}

// contractValue validates a value against a runtime contract document and decodes it.
func contractValue[T any](name string, value any) (T, bool) {
	var out T
	encoded := jsjson.MustStringify(value)
	return out, runtime.Validate(name, encoded) == nil && json.Unmarshal(encoded, &out) == nil
}

// Create records a request typed into the console as the first input revision of a new logical request. The
// actor needs current contributor access to the project and becomes its requester; an assignee, when named,
// must be an enabled project member above viewer. Title and body are stored with known credentials redacted
// and stay business input, never approval or authority. A retry with the same idempotency key (at most 200
// UTF-16 code units; a new one when nil) answers the request already recorded, its title and body compared after
// the same redaction, while a different title or body under that key is rejected with conflict. The request
// waits as received and is analysed through the same path as a ticket request: under the current authority of
// its requester, its assignee or a project administrator, against the source version and baseline current
// when that analysis is admitted.
func (r *Requests) Create(ctx context.Context, actor *cstore.User, projectID string, raw any, idempotencyKey *string) (Request, error) {
	input, ok := contractValue[runtime.RequestInput]("requestInput", raw)
	if !ok {
		return Request{}, invalid()
	}
	key := ""
	if idempotencyKey != nil {
		key = *idempotencyKey
	} else {
		var err error
		if key, err = platform.RandomUUID(); err != nil {
			return Request{}, err
		}
	}
	if jsjson.Length(key) > 200 {
		return Request{}, invalid()
	}
	logicalKey := platform.Hash(projectID + ":direct:" + actor.ID + ":" + key)
	var result Request
	err := r.ctx.Write(ctx, actor.ID, projectID, "request.created", logicalKey, func(ctx context.Context) error {
		if _, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		// A retry is compared as it would be stored, so redacted text still matches the recorded request.
		redact, err := r.ctx.Store.Redactor(ctx, projectID)
		if err != nil {
			return err
		}
		title, body := redact(input.Title), redact(input.Body)
		requests, err := listRecords[cstore.WorkRequest](ctx, r.ctx.Store, "requests", inProject(projectID))
		if err != nil {
			return err
		}
		if index := slices.IndexFunc(requests, func(item Request) bool { return item.Value.LogicalKey == logicalKey }); index >= 0 {
			existing := requests[index]
			result = existing
			return check(existing.Value.Title == title && existing.Value.Body == body, domain.Conflict)
		}
		assignee, hasAssignee := input.AssigneeID.Get()
		if hasAssignee && assignee != "" {
			user, err := r.ctx.User(ctx, assignee)
			if err != nil {
				return err
			}
			role, err := r.ctx.Role(ctx, user.ID, projectID)
			if err != nil {
				return err
			}
			if err := check(role != cstore.Viewer, domain.Forbidden); err != nil {
				return err
			}
		}
		entity, err := r.ctx.Entity(projectID, "")
		if err != nil {
			return err
		}
		var assigneeID any
		if hasAssignee {
			assigneeID = assignee
		}
		result, err = putRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", entity.Object().
			Set("title", title).Set("body", body).Set("initiatorId", actor.ID).Set("assigneeId", assigneeID).
			Set("logicalKey", logicalKey).Set("predecessorId", nil).
			Set("source", jsjson.Obj("provider", string(cstore.Direct), "objectId", logicalKey, "revision", "1", "url", nil)).
			Set("state", string(cstore.Received)).Set("analysis", nil).Set("decisionIds", []any{}), 0)
		return err
	})
	if err != nil {
		return Request{}, err
	}
	return result, nil
}

// Answer records the answer to a request waiting for clarification as the next input revision of the same
// logical request; the answered revision and its analysis remain unchanged history.
//
// Only the requester or the assigned contributor answers, while holding contributor access to the project;
// project administrators who are neither, viewers and other members are rejected with forbidden. The answered
// revision must be the latest revision, still needs_clarification, and the revision the caller reviewed;
// otherwise the answer is rejected with conflict or not_ready and nothing is recorded. The answer (its body
// trimmed, 1 to 20000 code points, redacted) carries the questions it answers and is plain request text: it
// grants no approval, role or policy. A request a ticket connection took in is answered only by editing its
// ticket: its answer is rejected with invalid_input and nothing is recorded. The answer revision of a subtask or
// discovered request keeps its origin, parent and dependencies; one of a started subtask that the newest parent
// revision, once analysed, dropped keeps only its origin and continues as its owner's own work. While that
// newest revision waits for analysis the answer stays in the split, and the analysis settles it like any
// subtask of an earlier revision.
//
// Resending the identical answer returns the revision it created. A resend is recognized only when the newer
// revision is exactly the answer revision this call would have created (the answered source revision plus
// `+answer.{n}` with n answers, the same source text, and this actor's identical last answer). A newer ticket
// revision that copied earlier answers is never mistaken for a resend.
func (r *Requests) Answer(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (Request, error) {
	object, ok := strictObject(raw, "revision", "body")
	if !ok {
		return Request{}, invalid()
	}
	inputRevision, ok := positiveInteger(object, "revision")
	text, isText := object.String("body")
	text = jsjson.Trim(text)
	if !ok || !isText || jsjson.CodePoints(text) < 1 || jsjson.CodePoints(text) > 20000 {
		return Request{}, invalid()
	}
	var result Request
	err := r.ctx.Write(ctx, actor.ID, projectID, "request.answered", id, func(ctx context.Context) error {
		request, err := requireRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", id)
		if err != nil {
			return err
		}
		current := request.Value
		if err := check(current.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		if _, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		if err := check(current.InitiatorID == actor.ID || (current.AssigneeID != nil && *current.AssigneeID == actor.ID), domain.Forbidden); err != nil {
			return err
		}
		successor, err := SuccessorRevision(ctx, r.ctx.Store, current)
		if err != nil {
			return err
		}
		body, err := r.ctx.Store.Redact(ctx, projectID, text)
		if err != nil {
			return err
		}
		sourceBody := requestSourceBody(current)
		count := len(current.Answers) + 1
		revision := current.Source.Revision + "+answer." + jsjson.FormatNumber(float64(count))
		if successor != nil && current.Revision == inputRevision {
			next := successor.Value
			answers := next.Answers
			if next.Source.Revision == revision && len(answers) == count && next.SourceBody != nil && *next.SourceBody == sourceBody &&
				answers[count-1].ActorID == actor.ID && answers[count-1].Body == body {
				result = *successor
				return nil
			}
		}
		if err := check(current.Revision == inputRevision && successor == nil, domain.Conflict); err != nil {
			return err
		}
		// A ticket request is answered only by editing its ticket, so the ticket shows what was decided and its
		// review, seal and recovery cover the answer.
		if err := check(!r.tickets.NeedsTicketReview(current), domain.InvalidInput); err != nil {
			return err
		}
		if err := check(current.State == cstore.NeedsClarification && current.Analysis != nil, domain.NotReady); err != nil {
			return err
		}
		analysis, _ := request.Object.Object("analysis")
		answers := []any{}
		if list, ok := orNull(member(request.Object, "answers")).([]any); ok {
			answers = append(answers, list...)
		}
		answers = append(answers, jsjson.Obj("actorId", actor.ID, "at", float64(r.ctx.Now()),
			"questions", member(analysis, "uncertainties"), "body", body))
		// A subtask or discovered request stays one: it keeps its parent and dependencies, so it never splits or
		// discovers work itself and its parent and dependents follow this revision. A started subtask that the
		// newest, analysed parent revision dropped continues as its owner's own work, outside the replaced split.
		detached, err := DroppedByParentRevision(ctx, r.ctx.Store, current)
		if err != nil {
			return err
		}
		withAnswers, err := requestanswers.BodyWithAnswers(sourceBody, answers)
		if err != nil {
			return err
		}
		entity, err := r.ctx.Entity(projectID, "")
		if err != nil {
			return err
		}
		source, _ := request.Object.Object("source")
		next := entity.Object().Set("title", current.Title).Set("body", withAnswers).Set("sourceBody", sourceBody).
			Set("answers", answers).Set("initiatorId", current.InitiatorID).Set("assigneeId", str(current.AssigneeID)).
			Set("logicalKey", current.LogicalKey).Set("predecessorId", current.ID).
			Set("source", source.Clone().Set("revision", current.Source.Revision+"+answer."+jsjson.FormatNumber(float64(len(answers)))))
		if origin := member(request.Object, "origin"); jsjson.Truthy(origin) {
			next.Set("origin", origin)
		}
		if parent := member(request.Object, "parentId"); jsjson.Truthy(parent) && !detached {
			dependsOn := orNull(member(request.Object, "dependsOn"))
			if dependsOn == nil {
				dependsOn = []any{}
			}
			next.Set("parentId", parent).Set("dependsOn", dependsOn)
		}
		next.Set("state", string(cstore.Received)).Set("analysis", nil).Set("decisionIds", []any{})
		result, err = putRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", next, 0)
		return err
	})
	if err != nil {
		return Request{}, err
	}
	return result, nil
}

// The review actions on a decision.
const (
	Approve        = "approve"
	RequestChanges = "request_changes"
	Reject         = "reject"
)

func reviewAction(value any) (string, bool) {
	action, ok := value.(string)
	return action, ok && (action == Approve || action == RequestChanges || action == Reject)
}

// reviewEntry is one decision revision of a review.
type reviewEntry struct {
	id       string
	revision float64
}

// ReviewDecision reviews one decision revision (the input's revision, with the action approve,
// request_changes or reject and the opinion a return states), as ReviewDecisions does for a bundle of it alone.
func (r *Requests) ReviewDecision(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (Decision, error) {
	object, ok := strictObject(raw, "revision", "action", "opinion")
	if !ok {
		return Decision{}, invalid()
	}
	revision, ok := positiveInteger(object, "revision")
	action, isAction := reviewAction(member(object, "action"))
	if !ok || !isAction {
		return Decision{}, invalid()
	}
	bundle := jsjson.Obj("decisions", []any{jsjson.Obj("id", id, "revision", revision)}, "action", action)
	if opinion, stated := object.Get("opinion"); stated {
		bundle.Set("opinion", opinion)
	}
	reviewed, err := r.ReviewDecisions(ctx, actor, projectID, bundle)
	if err != nil {
		return Decision{}, err
	}
	return reviewed[0], nil
}

// ReviewDecisions reviews a bundle of 1 to 50 decision revisions, each named once, with one action. A return
// (request_changes or reject) states an opinion for the whole bundle, which each returned decision keeps with the
// project's secrets redacted and from which Milo redrafts it (see PendingRedraft); an approval states none. The actor
// needs contributor access, and every decision belongs to the project (not_found). An approval needs the
// project's adopted baseline to be the source's current version (not_ready). In one transaction, recorded as
// the actor's decisions.reviewed, each member must be a decision whose request the actor owns, at the reviewed
// revision and on the request's current basis (conflict); an approval also needs a request that is not
// cancelled (cancelled) and a valid decision scope (see AssertDecisionScope). Approval then records the
// members in prerequisite order, other actions in the reverse order, a cycle among them being invalid_input,
// so the bundle commits only after every member's authority and basis pass. The answer is in the bundle's
// order.
func (r *Requests) ReviewDecisions(ctx context.Context, actor *cstore.User, projectID string, raw any) ([]Decision, error) {
	object, ok := strictObject(raw, "decisions", "action", "opinion")
	if !ok {
		return nil, invalid()
	}
	action, isAction := reviewAction(member(object, "action"))
	list, isList := member(object, "decisions").([]any)
	if !isAction || !isList || len(list) < 1 || len(list) > 50 {
		return nil, invalid()
	}
	stated, isStated := object.Get("opinion")
	opinion, ok := opinionOf(stated, isStated, action)
	if !ok {
		return nil, invalid()
	}
	entries := make([]reviewEntry, len(list))
	for i, item := range list {
		entry, ok := strictObject(item, "id", "revision")
		if !ok {
			return nil, invalid()
		}
		id, isID := textOf(member(entry, "id"), 1, math.MaxInt)
		revision, isRevision := positiveInteger(entry, "revision")
		if !isID || !isRevision {
			return nil, invalid()
		}
		entries[i] = reviewEntry{id, revision}
	}
	if _, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
		return nil, err
	}
	ids := make([]string, len(entries))
	for i, entry := range entries {
		ids[i] = entry.id
	}
	if !uniqueStrings(ids) {
		return nil, invalid()
	}
	for _, entry := range entries {
		decision, err := requireRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", entry.id)
		if err != nil {
			return nil, err
		}
		if err := check(decision.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return nil, err
		}
	}
	if action == Approve {
		source, err := r.ctx.CurrentSource(ctx, actor.ID, projectID)
		if err != nil {
			return nil, err
		}
		project, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Viewer)
		if err != nil {
			return nil, err
		}
		var baseline *Stored[cstore.Baseline]
		if id := text(project.BaselineID); id != "" {
			if baseline, err = getRecord[cstore.Baseline](ctx, r.ctx.Store, "baselines", id); err != nil {
				return nil, err
			}
		}
		if err := check(baseline != nil && baseline.Value.Status == cstore.BaselineStatusAdopted &&
			baseline.Value.AdoptedSHA != nil && *baseline.Value.AdoptedSHA == source.BranchSHA, domain.NotReady); err != nil {
			return nil, err
		}
	}
	var result []Decision
	err := r.ctx.Write(ctx, actor.ID, projectID, "decisions.reviewed", strings.Join(ids, ","), func(ctx context.Context) error {
		selected := map[string]reviewEntry{}
		for _, entry := range entries {
			selected[entry.id] = entry
		}
		for _, entry := range entries {
			decision, request, project, err := r.reviewed(ctx, actor, entry.id)
			if err != nil {
				return err
			}
			basis, err := r.ctx.Basis(ctx, project, request.Object)
			if err != nil {
				return err
			}
			if err := check(decision.Value.Revision == entry.revision && decision.Value.Basis == basis, domain.Conflict); err != nil {
				return err
			}
			if action == Approve {
				if err := check(request.Value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
					return err
				}
				if err := AssertDecisionScope(ctx, r.ctx, project, decision); err != nil {
					return err
				}
			}
		}
		var ordered []string
		visited := map[string]bool{}
		var visit func(id string, stack []string) error
		visit = func(id string, stack []string) error {
			if visited[id] {
				return nil
			}
			if contains(stack, id) {
				return invalid()
			}
			decision, err := requireRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", id)
			if err != nil {
				return err
			}
			for _, dependency := range decision.Value.Prerequisites {
				if _, ok := selected[dependency]; ok {
					if err := visit(dependency, append(slices.Clone(stack), id)); err != nil {
						return err
					}
				}
			}
			visited[id] = true
			ordered = append(ordered, id)
			return nil
		}
		for _, entry := range entries {
			if err := visit(entry.id, nil); err != nil {
				return err
			}
		}
		if action != Approve {
			slices.Reverse(ordered)
		}
		reviewed := map[string]Decision{}
		for _, id := range ordered {
			decision, err := r.recordReview(ctx, actor, projectID, id, selected[id].revision, action, opinion)
			if err != nil {
				return err
			}
			reviewed[id] = decision
		}
		result = make([]Decision, len(entries))
		for i, entry := range entries {
			result[i] = reviewed[entry.id]
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return result, nil
}

// reviewed is a decision, its request and the project of that request the actor owns.
func (r *Requests) reviewed(ctx context.Context, actor *cstore.User, id string) (Decision, Request, *cstore.Project, error) {
	decision, err := requireRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", id)
	if err != nil {
		return Decision{}, Request{}, nil, err
	}
	request, err := requireRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", decision.Value.RequestID)
	if err != nil {
		return Decision{}, Request{}, nil, err
	}
	project, err := r.ctx.OwnRequest(ctx, actor.ID, request.Value)
	if err != nil {
		return Decision{}, Request{}, nil, err
	}
	return decision, request, project, nil
}

// frozenObjects are frozen decision revisions as a decision records them: id, revision, digest.
func frozenObjects(frozen []cstore.FrozenDecision) []any {
	out := make([]any, len(frozen))
	for i, item := range frozen {
		out[i] = jsjson.Obj("id", item.ID, "revision", item.Revision, "digest", item.Digest)
	}
	return out
}

func (r *Requests) recordReview(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, action, opinion string) (Decision, error) {
	decision, request, project, err := r.reviewed(ctx, actor, id)
	if err != nil {
		return Decision{}, err
	}
	if err := check(decision.Value.ProjectID == projectID, domain.NotFound); err != nil {
		return Decision{}, err
	}
	if err := check(decision.Value.Revision == revision, domain.Conflict); err != nil {
		return Decision{}, err
	}
	if action == Approve {
		if err := check(request.Value.State != cstore.WorkRequestStateCancelled, domain.Cancelled); err != nil {
			return Decision{}, err
		}
	}
	basis, err := r.ctx.Basis(ctx, project, request.Object)
	if err != nil {
		return Decision{}, err
	}
	if err := check(decision.Value.Basis == basis, domain.Conflict); err != nil {
		return Decision{}, err
	}
	prerequisites := []cstore.FrozenDecision{}
	if action == Approve {
		if err := AssertDecisionScope(ctx, r.ctx, project, decision); err != nil {
			return Decision{}, err
		}
		if prerequisites, err = r.approvals.ApprovedDecisions(ctx, projectID, decision.Value.Prerequisites, false); err != nil {
			return Decision{}, err
		}
		if decision.Value.Status == cstore.Approved {
			if _, err := r.approvals.ApprovedDecisions(ctx, projectID, []string{id}, false); err != nil {
				return Decision{}, err
			}
			return decision, r.refreshDecisionReadiness(ctx, request.Value.ID)
		}
	}
	status := map[string]cstore.DecisionStatus{Approve: cstore.Approved, Reject: cstore.DecisionStatusRejected,
		RequestChanges: cstore.ChangesRequested}[action]
	var approvedBy any
	if action == Approve {
		approvedBy = actor.ID
	}
	next := decision.Object.Clone().
		Set("status", string(status)).Set("approvedBy", approvedBy).Set("approvedPrerequisites", frozenObjects(prerequisites)).
		Set("updatedAt", r.ctx.Now())
	if action != Approve {
		redact, err := r.ctx.Store.Redactor(ctx, projectID)
		if err != nil {
			return Decision{}, err
		}
		next.Set("opinion", jsjson.Obj("action", action, "body", redact(opinion), "actorId", actor.ID, "at", r.ctx.Now(),
			"revision", revision))
	}
	updated, err := putRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", next, revision)
	if err != nil {
		return Decision{}, err
	}
	if err := r.refreshDecisionReadiness(ctx, request.Value.ID); err != nil {
		return Decision{}, err
	}
	if action != Approve {
		if err := r.approvals.InvalidateDependents(ctx, projectID, id, ""); err != nil {
			return Decision{}, err
		}
	}
	return updated, r.ctx.Store.Audit(ctx, projectID, actor.ID, "decision.reviewed", id, r.ctx.Now())
}

// refreshDecisionReadiness makes the request ready once its decisions are (a cancelled request stays
// cancelled) and needs_decision otherwise: decision review can finish while model or profile adoption waits,
// and every execution prerequisite still gates readiness.
func (r *Requests) refreshDecisionReadiness(ctx context.Context, requestID string) error {
	current, err := requireRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", requestID)
	if err != nil {
		return err
	}
	ready, err := r.approvals.RequestDecisionsReady(ctx, current.Value, current.Object)
	if err != nil {
		return err
	}
	state := cstore.NeedsDecision
	switch {
	case current.Value.State == cstore.WorkRequestStateCancelled:
		state = cstore.WorkRequestStateCancelled
	case ready:
		state = cstore.Ready
	}
	if state == current.Value.State {
		return nil
	}
	_, err = putRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests",
		current.Object.Clone().Set("state", string(state)).Set("updatedAt", r.ctx.Now()), current.Value.Revision)
	return err
}

// ReviseDecision lets a request's owner revise a decision's prose; its business scope and criteria stay those
// of the request. The input names the decision revision, the body (1 to 100000 code points), the verification
// (at least one text of 1 to 4000), up to 50 prerequisites of the project that form no cycle and do not include
// the decision, and optionally the scope, the required scenarios and the adoption prerequisites, which may not
// differ from what the request's analysis and the recorded decision make them (invalid_input; not_ready for a
// decision without a validated scope). The body, the verification and the scope owner's rationale are stored
// with the project's secrets redacted. A revision that changes nothing answers the decision as it is; any other
// leaves the decision proposed again on the request's current basis, sends the request back to decision and
// invalidates the decisions that depend on it, recorded as the actor's decision.revised.
func (r *Requests) ReviseDecision(ctx context.Context, actor *cstore.User, projectID, id string, raw any) (Decision, error) {
	input, ok := strictObject(raw, "revision", "body", "verification", "prerequisites", "scope", "requiredScenarios",
		"adoptionPrerequisites")
	if !ok {
		return Decision{}, invalid()
	}
	inputRevision, okRevision := positiveInteger(input, "revision")
	inputBody, okBody := textOf(member(input, "body"), 1, 100000)
	verification, okVerification := textsOf(member(input, "verification"), 1, 4000)
	prerequisites, okPrerequisites := textsOf(member(input, "prerequisites"), 0, math.MaxInt)
	if !okRevision || !okBody || !okVerification || len(verification) < 1 || !okPrerequisites || len(prerequisites) > 50 {
		return Decision{}, invalid()
	}
	var scope *cstore.DecisionScope
	if value, present := input.Get("scope"); present {
		decoded, ok := contractValue[cstore.DecisionScope]("decisionScope", value)
		if !ok {
			return Decision{}, invalid()
		}
		scope = &decoded
	}
	var requiredScenarios []any
	_, hasScenarios := input.Get("requiredScenarios")
	if hasScenarios {
		list, ok := member(input, "requiredScenarios").([]any)
		if !ok {
			return Decision{}, invalid()
		}
		requiredScenarios = []any{}
		for _, item := range list {
			scenario, ok := contractValue[cstore.BusinessScenario]("businessScenario", item)
			if !ok {
				return Decision{}, invalid()
			}
			requiredScenarios = append(requiredScenarios, scenarioObject(scenario))
		}
	}
	var adoptionInput []any
	_, hasAdoptions := input.Get("adoptionPrerequisites")
	if hasAdoptions {
		list, ok := member(input, "adoptionPrerequisites").([]any)
		if !ok || len(list) > 50 {
			return Decision{}, invalid()
		}
		adoptionInput = []any{}
		for _, item := range list {
			ref, ok := contractValue[cstore.DecisionAdoptionPrerequisite]("decisionAdoption", item)
			if !ok {
				return Decision{}, invalid()
			}
			adoptionInput = append(adoptionInput, referenceObject(AdoptionReference{Kind: ref.Kind, ID: ref.ID,
				Revision: ref.Revision, Impact: ref.Impact}))
		}
	}
	var result Decision
	err := r.ctx.Write(ctx, actor.ID, projectID, "decision.revised", id, func(ctx context.Context) error {
		decision, err := requireRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", id)
		if err != nil {
			return err
		}
		if err := check(decision.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		request, err := requireRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", decision.Value.RequestID)
		if err != nil {
			return err
		}
		project, err := r.ctx.OwnRequest(ctx, actor.ID, request.Value)
		if err != nil {
			return err
		}
		if err := check(decision.Value.Revision == inputRevision, domain.Conflict); err != nil {
			return err
		}
		if contains(prerequisites, id) || !uniqueStrings(prerequisites) {
			return invalid()
		}
		if err := r.approvals.AssertAcyclicDecision(ctx, projectID, id, prerequisites); err != nil {
			return err
		}
		for _, dependency := range prerequisites {
			stored, err := requireRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", dependency)
			if err != nil {
				return err
			}
			if err := check(stored.Value.ProjectID == projectID, domain.NotFound); err != nil {
				return err
			}
		}
		redact, err := r.ctx.Store.Redactor(ctx, projectID)
		if err != nil {
			return err
		}
		// The owner's rationale is the one prose a revised scope may change; it is kept redacted, as the body is.
		var scopeValue any = member(decision.Object, "scope")
		if scope != nil {
			if scope.Owner.Rationale != nil {
				redacted := redact(*scope.Owner.Rationale)
				scope.Owner.Rationale = &redacted
			}
			scopeValue = scopeObject(*scope)
		}
		var contract *Contract
		if decision.Value.Scope != nil {
			if contract, err = DecisionContract(request.Object, scopeValue); err != nil {
				return err
			}
		}
		if err := check(scope == nil || contract != nil, domain.NotReady); err != nil {
			return err
		}
		if contract != nil {
			if err := AssertPreservedDecisionCriteria(decision, contract); err != nil {
				return err
			}
			before, after := decision.Value.Scope.Owner, contract.Scope.Owner
			existing := func(mode cstore.DecisionScopeOwnerMode) bool { return mode == cstore.Reuse || mode == cstore.Amend }
			if after.Path != before.Path || after.Question != before.Question || after.Boundary != before.Boundary ||
				!equalNullable(after.BranchOf, before.BranchOf) ||
				(after.Mode != before.Mode && (!existing(after.Mode) || !existing(before.Mode))) {
				return invalid()
			}
			if hasScenarios && platform.Hash(requiredScenarios) != platform.Hash(contract.RequiredScenariosValue()) {
				return invalid()
			}
		} else if hasScenarios {
			return fail(domain.NotReady)
		}
		// Editing prose does not remove administrator adoption conditions recorded for this request.
		recordedAdoptions := orNull(member(decision.Object, "adoptionPrerequisites"))
		if hasAdoptions {
			references := []any{}
			if list, ok := recordedAdoptions.([]any); ok {
				for _, item := range list {
					if object, ok := item.(*jsjson.Object); ok {
						reference := object.Clone()
						reference.Delete("digest")
						references = append(references, reference)
					} else {
						references = append(references, item)
					}
				}
			}
			if platform.Hash(adoptionInput) != platform.Hash(references) {
				return invalid()
			}
		}
		body := redact(inputBody)
		if contract != nil {
			if body, err = PreserveDecisionCriteria(body, contract); err != nil {
				return err
			}
		}
		redactedVerification := make([]any, len(verification))
		for i, item := range verification {
			redactedVerification[i] = redact(item)
		}
		basis, err := r.ctx.Basis(ctx, project, request.Object)
		if err != nil {
			return err
		}
		fields := jsjson.Obj("body", body, "verification", redactedVerification, "prerequisites", stringValues(prerequisites),
			"basis", basis)
		if contract != nil {
			recorded := contract.Recorded()
			for _, key := range recorded.Keys() {
				value, _ := recorded.Get(key)
				fields.Set(key, value)
			}
		}
		if jsjson.Truthy(recordedAdoptions) {
			fields.Set("adoptionPrerequisites", recordedAdoptions)
		}
		unchanged := true
		for _, key := range fields.Keys() {
			value, _ := fields.Get(key)
			unchanged = unchanged && platform.Hash(value) == platform.Hash(orNull(member(decision.Object, key)))
		}
		if unchanged {
			result = decision
			return nil
		}
		next := decision.Object.Clone()
		for _, key := range fields.Keys() {
			value, _ := fields.Get(key)
			next.Set(key, value)
		}
		next.Set("status", string(cstore.DecisionStatusProposed)).Set("approvedBy", nil).Set("approvedPrerequisites", []any{}).
			Set("updatedAt", r.ctx.Now())
		if result, err = putRecord[cstore.Decision](ctx, r.ctx.Store, "decisions", next, inputRevision); err != nil {
			return err
		}
		state := cstore.NeedsDecision
		if request.Value.State == cstore.WorkRequestStateCancelled {
			state = cstore.WorkRequestStateCancelled
		}
		if _, err := putRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests",
			request.Object.Clone().Set("state", string(state)).Set("updatedAt", r.ctx.Now()), request.Value.Revision); err != nil {
			return err
		}
		return r.approvals.InvalidateDependents(ctx, projectID, id, "")
	})
	if err != nil {
		return Decision{}, err
	}
	return result, nil
}
