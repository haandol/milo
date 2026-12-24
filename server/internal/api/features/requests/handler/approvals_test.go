package requestshandler

import (
	"context"
	"errors"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// approvals stands for the projects feature's decision approval rules (the TypeScript
// projects/handler/approvals.ts), written out here only so the fixture cases run them as the TypeScript
// services did.
type approvals struct {
	ctx   *platform.Context
	calls []string
}

var _ Approvals = (*approvals)(nil)

// approvalDigest is the fingerprint of a decision's reviewed content.
func approvalDigest(decision *jsjson.Object) string {
	content := jsjson.NewObject()
	for _, key := range []string{"body", "verification", "prerequisites", "scope", "originalRequest", "requiredScenarios",
		"owningContracts", "adoptionPrerequisites", "basis"} {
		content.Set(key, member(decision, key))
	}
	return platform.Hash(content)
}

func (a *approvals) ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error) {
	a.calls = append(a.calls, "approved "+strings.Join(ids, ","))
	all := map[string]cstore.FrozenDecision{}
	var visit func(id string, stack []string) ([]cstore.FrozenDecision, error)
	visit = func(id string, stack []string) ([]cstore.FrozenDecision, error) {
		if contains(stack, id) {
			return nil, fail(domain.InvalidInput)
		}
		decision, err := requireRecord[cstore.Decision](ctx, a.ctx.Store, "decisions", id)
		if err != nil {
			return nil, err
		}
		if err := check(decision.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return nil, err
		}
		if err := check(decision.Value.Status == cstore.Approved, domain.NotReady); err != nil {
			return nil, err
		}
		if requireAdoptions {
			evolutions, err := listRecords[cstore.Evolution](ctx, a.ctx.Store, "evolutions", inProject(projectID))
			if err != nil {
				return nil, err
			}
			for _, bundle := range evolutions {
				if bundle.Value.Status == cstore.EvolutionStatusProposed && slices.ContainsFunc(bundle.Value.Targets,
					func(target cstore.EvolutionTarget) bool { return string(target.Kind) == "decision" && target.ID == id }) {
					return nil, fail(domain.NotReady)
				}
			}
		}
		project, err := requireRecord[cstore.Project](ctx, a.ctx.Store, "projects", projectID)
		if err != nil {
			return nil, err
		}
		if err := AssertDecisionScope(ctx, a.ctx, project.Value, decision); err != nil {
			return nil, err
		}
		if requireAdoptions {
			ready, err := DecisionAdoptionsReady(ctx, a.ctx, project.Value, decision)
			if err != nil {
				return nil, err
			}
			if !ready {
				return nil, fail(domain.NotReady)
			}
		}
		var dependencies []cstore.FrozenDecision
		for _, dependency := range decision.Value.Prerequisites {
			frozen, err := visit(dependency, append(slices.Clone(stack), id))
			if err != nil {
				return nil, err
			}
			dependencies = append(dependencies, frozen...)
		}
		byID := map[string]cstore.FrozenDecision{}
		var unique []cstore.FrozenDecision
		for _, dependency := range dependencies {
			if _, ok := byID[dependency.ID]; !ok {
				unique = append(unique, dependency)
			}
			byID[dependency.ID] = dependency
		}
		for i := range unique {
			unique[i] = byID[unique[i].ID]
		}
		slices.SortStableFunc(unique, func(x, y cstore.FrozenDecision) int { return js.LocaleCompare(x.ID, y.ID) })
		recorded := orNull(member(decision.Object, "approvedPrerequisites"))
		if recorded == nil {
			recorded = []any{}
		}
		if string(jsjson.MustStringify(frozenObjects(unique))) != string(jsjson.MustStringify(recorded)) {
			return nil, fail(domain.NotReady)
		}
		frozen := cstore.FrozenDecision{ID: decision.Value.ID, Revision: decision.Value.Revision, Digest: approvalDigest(decision.Object)}
		all[id] = frozen
		return append(unique, frozen), nil
	}
	for _, id := range ids {
		if _, err := visit(id, nil); err != nil {
			return nil, err
		}
	}
	out := []cstore.FrozenDecision{}
	for _, frozen := range all {
		out = append(out, frozen)
	}
	slices.SortStableFunc(out, func(x, y cstore.FrozenDecision) int { return js.LocaleCompare(x.ID, y.ID) })
	return out, nil
}

func (a *approvals) AssertAcyclicDecision(ctx context.Context, projectID, id string, prerequisites []string) error {
	var visit func(next string, stack []string) error
	visit = func(next string, stack []string) error {
		if contains(stack, next) {
			return fail(domain.InvalidInput)
		}
		decision, err := requireRecord[cstore.Decision](ctx, a.ctx.Store, "decisions", next)
		if err != nil {
			return err
		}
		if err := check(decision.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		for _, dependency := range decision.Value.Prerequisites {
			if err := visit(dependency, append(slices.Clone(stack), next)); err != nil {
				return err
			}
		}
		return nil
	}
	for _, dependency := range prerequisites {
		if err := visit(dependency, []string{id}); err != nil {
			return err
		}
	}
	return nil
}

func (a *approvals) InvalidateDependents(ctx context.Context, projectID, id, _ string) error {
	a.calls = append(a.calls, "invalidate "+id)
	affected := newOrderedSet(id)
	decisions, err := listRecords[cstore.Decision](ctx, a.ctx.Store, "decisions", inProject(projectID))
	if err != nil {
		return err
	}
	for changed := true; changed; {
		changed = false
		for _, decision := range decisions {
			if !affected.has(decision.Value.ID) && slices.ContainsFunc(decision.Value.Prerequisites, affected.has) {
				affected.add(decision.Value.ID)
				changed = true
			}
		}
	}
	for _, decisionID := range affected.order {
		decision, err := requireRecord[cstore.Decision](ctx, a.ctx.Store, "decisions", decisionID)
		if err != nil {
			return err
		}
		if decisionID != id && decision.Value.Status == cstore.Approved {
			if _, err := putRecord[cstore.Decision](ctx, a.ctx.Store, "decisions", reopened(decision.Object, a.ctx.Now()), decision.Value.Revision); err != nil {
				return err
			}
		}
		request, err := requireRecord[cstore.WorkRequest](ctx, a.ctx.Store, "requests", decision.Value.RequestID)
		if err != nil {
			return err
		}
		if request.Value.State != cstore.NeedsDecision && request.Value.State != cstore.WorkRequestStateCancelled {
			if _, err := putRecord[cstore.WorkRequest](ctx, a.ctx.Store, "requests",
				request.Object.Clone().Set("state", string(cstore.NeedsDecision)).Set("updatedAt", a.ctx.Now()), request.Value.Revision); err != nil {
				return err
			}
		}
	}
	runs, err := listRecords[cstore.RunsClass](ctx, a.ctx.Store, "runs", inProject(projectID))
	if err != nil {
		return err
	}
	for _, run := range runs {
		if slices.ContainsFunc(run.Value.DecisionIDS, affected.has) || slices.ContainsFunc(run.Value.DecisionRevisions,
			func(frozen cstore.FrozenDecision) bool { return affected.has(frozen.ID) }) {
			if _, err := putRecord[cstore.RunsClass](ctx, a.ctx.Store, "runs",
				CancellationRequested(run, a.ctx.Now()).Set("reason", "승인한 결정 또는 선행 결정이 변경되었습니다."), run.Value.Revision); err != nil {
				return err
			}
		}
	}
	return nil
}

func (a *approvals) RequestDecisionsReady(ctx context.Context, value *cstore.WorkRequest, record *jsjson.Object) (bool, error) {
	request := Request{Value: value, Object: record}
	if len(request.Value.DecisionIDS) == 0 {
		return false, nil
	}
	ready, err := func() (bool, error) {
		if _, err := a.ApprovedDecisions(ctx, request.Value.ProjectID, request.Value.DecisionIDS, true); err != nil {
			return false, err
		}
		var decisions []*cstore.Decision
		for _, id := range request.Value.DecisionIDS {
			decision, err := requireRecord[cstore.Decision](ctx, a.ctx.Store, "decisions", id)
			if err != nil {
				return false, err
			}
			decisions = append(decisions, decision.Value)
		}
		return DecisionCoverageComplete(request.Object, decisions)
	}()
	var public *domain.Error
	if errors.As(err, &public) {
		return false, nil
	}
	return ready, err
}
