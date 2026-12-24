package projectshandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// DecisionScope is the requests feature's rules of a decision's scope, which approval relies on
// (requestshandler.DecisionScope: AssertDecisionScope, DecisionAdoptionsReady, DecisionCoverageComplete). Decisions
// and requests come with their records as stored, in their key order.
type DecisionScope interface {
	// Assert fails unless the decision's recorded scope, contract and basis still stand for its request and
	// the project's current model and adoptions (not_ready, conflict or not_found).
	Assert(ctx context.Context, project *cstore.Project, decision *cstore.Decision, record *jsjson.Object) error
	// AdoptionsReady reports whether every model or profile adoption the decision needs is in effect.
	AdoptionsReady(ctx context.Context, project *cstore.Project, decision *cstore.Decision, record *jsjson.Object) (bool, error)
	// CoverageComplete reports whether the decisions cover every context, rule, handoff, scenario and owning
	// path of the request's work scope.
	CoverageComplete(request *jsjson.Object, decisions []*cstore.Decision) (bool, error)
}

// Approvals are the rules approved decisions are used by: an approval binds every prerequisite revision,
// including prerequisites belonging to other requests, and a changed prerequisite invalidates its consumers.
type Approvals struct {
	ctx   *platform.Context
	scope DecisionScope
}

// NewApprovals returns the approval rules of the context with the requests feature's decision scope rules.
func NewApprovals(c *platform.Context, scope DecisionScope) *Approvals {
	return &Approvals{ctx: c, scope: scope}
}

// stoppedReason is the reason a run stopped by a changed decision records.
const stoppedReason = "승인한 결정 또는 선행 결정이 변경되었습니다."

func (a *Approvals) decision(ctx context.Context, id string) (*cstore.Decision, *jsjson.Object, error) {
	raw, err := a.ctx.Store.Require(ctx, "decisions", id)
	if err != nil {
		return nil, nil, err
	}
	decision, err := decode[cstore.Decision]("decisions", raw)
	if err != nil {
		return nil, nil, err
	}
	object, err := record(raw)
	if err != nil {
		return nil, nil, err
	}
	return decision, object, nil
}

// RequestDecisionsReady reports whether the request's decisions can carry its work: it has some, each is
// approved with its prerequisites as approved, its scope and adoptions still stand, and together they cover the
// request's work scope. Unchanged, still-authorized decisions remain usable after reanalysis; semantic changes
// require a fresh review. record is the request as stored. A public failure of a check answers false; any
// other failure is returned.
func (a *Approvals) RequestDecisionsReady(ctx context.Context, request *cstore.WorkRequest, record *jsjson.Object) (bool, error) {
	if len(request.DecisionIDS) == 0 {
		return false, nil
	}
	ready, err := func() (bool, error) {
		if _, err := a.ApprovedDecisions(ctx, request.ProjectID, request.DecisionIDS, true); err != nil {
			return false, err
		}
		decisions := make([]*cstore.Decision, len(request.DecisionIDS))
		for i, id := range request.DecisionIDS {
			decision, _, err := a.decision(ctx, id)
			if err != nil {
				return false, err
			}
			decisions[i] = decision
		}
		return a.scope.CoverageComplete(record, decisions)
	}()
	if err != nil && codeOf(err) != "" {
		return false, nil
	}
	return ready, err
}

// digest is the fingerprint of what a decision's approval stands for: its body, verification, prerequisites,
// scope, original request, required scenarios, owning contracts, adoption prerequisites and basis, each as
// stored, in the key order its record keeps.
func digest(object *jsjson.Object) string {
	keys := []string{"body", "verification", "prerequisites", "scope", "originalRequest", "requiredScenarios",
		"owningContracts", "adoptionPrerequisites", "basis"}
	bound := jsjson.NewObject()
	for _, key := range keys {
		bound.Set(key, member(object, key))
	}
	return platform.Hash(bound)
}

// FrozenRecords are frozen decisions as records keep them: id, revision, digest.
func FrozenRecords(frozen []cstore.FrozenDecision) []any {
	records := make([]any, len(frozen))
	for i, item := range frozen {
		records[i] = jsjson.Obj("id", item.ID, "revision", item.Revision, "digest", item.Digest)
	}
	return records
}

func sameFrozen(a, b []cstore.FrozenDecision) bool {
	return string(jsjson.MustStringify(FrozenRecords(a))) == string(jsjson.MustStringify(FrozenRecords(b)))
}

func byID(frozen []cstore.FrozenDecision) {
	slices.SortStableFunc(frozen, func(a, b cstore.FrozenDecision) int { return js.LocaleCompare(a.ID, b.ID) })
}

// ApprovedDecisions are the decisions with every prerequisite, transitively, frozen at their approved
// revisions and digests, ordered by id. Each must be the project's (not_found) and approved, with its scope
// still standing, and approved with exactly the frozen prerequisites it now has (not_ready); a prerequisite
// cycle is invalid_input. With requireAdoptions, a decision a proposed evolution targets, or whose adoptions
// are not in effect, is not_ready too.
func (a *Approvals) ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error) {
	all := map[string]cstore.FrozenDecision{}
	var order []string
	var visit func(id string, stack []string) ([]cstore.FrozenDecision, error)
	visit = func(id string, stack []string) ([]cstore.FrozenDecision, error) {
		if slices.Contains(stack, id) {
			return nil, fail(domain.InvalidInput)
		}
		decision, object, err := a.decision(ctx, id)
		if err != nil {
			return nil, err
		}
		if decision.ProjectID != projectID {
			return nil, fail(domain.NotFound)
		}
		if decision.Status != cstore.Approved {
			return nil, fail(domain.NotReady)
		}
		if requireAdoptions {
			evolutions, err := list[cstore.Evolution](ctx, a.ctx, "evolutions", projectID)
			if err != nil {
				return nil, err
			}
			for _, bundle := range evolutions {
				if bundle.Status == cstore.EvolutionStatusProposed && slices.ContainsFunc(bundle.Targets, func(target cstore.EvolutionTarget) bool {
					return target.Kind == cstore.EvolutionTargetKindDecision && target.ID == id
				}) {
					return nil, fail(domain.NotReady)
				}
			}
		}
		raw, err := a.ctx.Store.Require(ctx, "projects", projectID)
		if err != nil {
			return nil, err
		}
		project, err := decode[cstore.Project]("projects", raw)
		if err != nil {
			return nil, err
		}
		if err := a.scope.Assert(ctx, project, decision, object); err != nil {
			return nil, err
		}
		if requireAdoptions {
			ready, err := a.scope.AdoptionsReady(ctx, project, decision, object)
			if err != nil {
				return nil, err
			}
			if !ready {
				return nil, fail(domain.NotReady)
			}
		}
		var dependencies []cstore.FrozenDecision
		for _, dep := range decision.Prerequisites {
			frozen, err := visit(dep, append(slices.Clone(stack), id))
			if err != nil {
				return nil, err
			}
			dependencies = append(dependencies, frozen...)
		}
		// One entry per prerequisite: the first one's place, the last one's value, as a Map keeps them.
		var unique []cstore.FrozenDecision
		for _, dep := range dependencies {
			if i := slices.IndexFunc(unique, func(item cstore.FrozenDecision) bool { return item.ID == dep.ID }); i >= 0 {
				unique[i] = dep
			} else {
				unique = append(unique, dep)
			}
		}
		byID(unique)
		if !sameFrozen(unique, decision.ApprovedPrerequisites) {
			return nil, fail(domain.NotReady)
		}
		frozen := cstore.FrozenDecision{ID: decision.ID, Revision: decision.Revision, Digest: digest(object)}
		if _, ok := all[id]; !ok {
			order = append(order, id)
		}
		all[id] = frozen
		return append(unique, frozen), nil
	}
	for _, id := range ids {
		if _, err := visit(id, nil); err != nil {
			return nil, err
		}
	}
	result := make([]cstore.FrozenDecision, len(order))
	for i, id := range order {
		result[i] = all[id]
	}
	byID(result)
	return result, nil
}

// AssertFrozenDecisions fails with conflict unless the run's decisions, approved as they are now, are still
// the revisions the run froze.
func (a *Approvals) AssertFrozenDecisions(ctx context.Context, run *cstore.RunsClass) error {
	current, err := a.ApprovedDecisions(ctx, run.ProjectID, run.DecisionIDS, true)
	if err != nil {
		return err
	}
	if !sameFrozen(current, run.DecisionRevisions) {
		return fail(domain.Conflict)
	}
	return nil
}

// AssertAcyclicDecision fails with invalid_input when giving decision id these prerequisites would make it its
// own prerequisite, and with not_found when a prerequisite is another project's.
func (a *Approvals) AssertAcyclicDecision(ctx context.Context, projectID, id string, prerequisites []string) error {
	var visit func(next string, stack []string) error
	visit = func(next string, stack []string) error {
		if slices.Contains(stack, next) {
			return fail(domain.InvalidInput)
		}
		decision, _, err := a.decision(ctx, next)
		if err != nil {
			return err
		}
		if decision.ProjectID != projectID {
			return fail(domain.NotFound)
		}
		for _, dep := range decision.Prerequisites {
			if err := visit(dep, append(slices.Clone(stack), next)); err != nil {
				return err
			}
		}
		return nil
	}
	for _, dep := range prerequisites {
		if err := visit(dep, []string{id}); err != nil {
			return err
		}
	}
	return nil
}

// InvalidateDependents fences the work of a changed decision, inside the caller's transaction: its transitive
// consumers lose their approval (proposed again, with no approver and no approved prerequisites), the requests
// of the decision and its consumers wait for a decision again unless cancelled, and every run of those
// decisions other than producingRunID (empty for none) is asked to stop.
func (a *Approvals) InvalidateDependents(ctx context.Context, projectID, id, producingRunID string) error {
	c := a.ctx
	decisions, err := list[cstore.Decision](ctx, c, "decisions", projectID)
	if err != nil {
		return err
	}
	affected := []string{id}
	for changed := true; changed; {
		changed = false
		for _, decision := range decisions {
			if !slices.Contains(affected, decision.ID) &&
				slices.ContainsFunc(decision.Prerequisites, func(dep string) bool { return slices.Contains(affected, dep) }) {
				affected = append(affected, decision.ID)
				changed = true
			}
		}
	}
	for _, decisionID := range affected {
		decision, object, err := a.decision(ctx, decisionID)
		if err != nil {
			return err
		}
		if decisionID != id && decision.Status == cstore.Approved {
			object = object.Clone().Set("status", string(cstore.DecisionStatusProposed)).Set("approvedBy", nil).
				Set("approvedPrerequisites", []any{}).Set("updatedAt", c.Now())
			if _, err := c.Store.Put(ctx, "decisions", jsjson.MustStringify(object), int64(decision.Revision)); err != nil {
				return err
			}
		}
		raw, err := c.Store.Require(ctx, "requests", decision.RequestID)
		if err != nil {
			return err
		}
		request, err := decode[cstore.WorkRequest]("requests", raw)
		if err != nil {
			return err
		}
		if request.State != cstore.NeedsDecision && request.State != cstore.WorkRequestStateCancelled {
			stored, err := record(raw)
			if err != nil {
				return err
			}
			stored = stored.Clone().Set("state", string(cstore.NeedsDecision)).Set("updatedAt", c.Now())
			if _, err := c.Store.Put(ctx, "requests", jsjson.MustStringify(stored), int64(request.Revision)); err != nil {
				return err
			}
		}
	}
	runs, err := c.Store.List(ctx, "runs", &projectID)
	if err != nil {
		return err
	}
	for _, raw := range runs {
		run, err := decode[cstore.RunsClass]("runs", raw)
		if err != nil {
			return err
		}
		uses := slices.ContainsFunc(run.DecisionIDS, func(id string) bool { return slices.Contains(affected, id) }) ||
			slices.ContainsFunc(run.DecisionRevisions, func(frozen cstore.FrozenDecision) bool { return slices.Contains(affected, frozen.ID) })
		if run.ID == producingRunID || !uses {
			continue
		}
		object, err := record(raw)
		if err != nil {
			return err
		}
		object = budget.CancellationRequested(object.Clone(), run, float64(c.Now()), false).
			Set("reason", stoppedReason).Set("updatedAt", c.Now())
		if _, err := c.Store.Put(ctx, "runs", jsjson.MustStringify(object), int64(run.Revision)); err != nil {
			return err
		}
	}
	return nil
}

func list[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID string) ([]*T, error) {
	raws, err := c.Store.List(ctx, kind, &projectID)
	if err != nil {
		return nil, err
	}
	values := make([]*T, len(raws))
	for i, raw := range raws {
		if values[i], err = decode[T](kind, raw); err != nil {
			return nil, err
		}
	}
	return values, nil
}
