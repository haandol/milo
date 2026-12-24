package requestshandler

import (
	"context"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Reconfirm is the question a request whose analysis or decisions rest on business meaning the adopted model
// states differently receives.
const Reconfirm = "채택한 업무 모델이 이 요청의 분석·결정과 다른 업무 의미를 말합니다. 현재 모델로 다시 분석하고 다시 만든 결정을 검토해야 합니다."

// staleDecision is the question naming a decision to review again under the changed meaning.
func staleDecision(title string) string {
	return "바뀐 업무 의미로 다시 검토해야 하는 결정입니다: " + js.PrefixUTF16(title, maxTitle)
}

// RequireMeaningReconfirmation moves requests whose analysis or decisions rest on business meaning that the
// project's currently adopted model states differently out of code work and into confirmation. A request
// qualifies when it is ready or needs_decision, was analysed on the model's baseline under another adopted
// model, and either its selected contexts, rules, steps, handoffs or terms differ from the adopted model or a
// decision's fixed basis no longer matches. Such a request becomes needs_clarification with reasons naming the
// changed elements and decisions; its approved decisions return to review, their dependents are invalidated
// and their work is fenced. Re-analysing against the current model and reviewing the regenerated decision
// confirms it again. Requests whose relevant meaning is unchanged keep their state and approvals. A ticket
// request whose content passed its review is not moved: the control loop analyses it again before its code
// work, with its review fixed, and drafts the decisions that analysis changes again (see PassedTicketWork). It
// runs inside the caller's transaction; a non-nil only limits the scan to the listed requests. It answers the
// moved request ids, in the store's order, and records each move as the actor's request.meaning_changed.
func RequireMeaningReconfirmation(ctx context.Context, c *platform.Context, tickets TicketReviews, approvals Approvals,
	projectID, actorID string, only []string) ([]string, error) {
	moved := []string{}
	stored, err := requireRecord[cstore.Project](ctx, c.Store, "projects", projectID)
	if err != nil {
		return nil, err
	}
	project := stored.Value
	if !project.OntologyEnabled || text(project.BaselineID) == "" {
		return moved, nil
	}
	baseline, err := getRecord[cstore.Baseline](ctx, c.Store, "baselines", *project.BaselineID)
	if err != nil {
		return nil, err
	}
	var model *Ontology
	if baseline != nil && text(baseline.Value.OntologyID) != "" {
		if model, err = getRecord[cstore.Ontology](ctx, c.Store, "ontologies", *baseline.Value.OntologyID); err != nil {
			return nil, err
		}
	}
	if model == nil || model.Value.Status != cstore.OntologyStatusAdopted {
		return moved, nil
	}
	listed, err := listRecords[cstore.WorkRequest](ctx, c.Store, "requests", inProject(projectID))
	if err != nil {
		return nil, err
	}
	for _, item := range listed {
		id := item.Value.ID
		if only != nil && !contains(only, id) {
			continue
		}
		// Invalidating an earlier request's decisions can move a dependent request; always read the current one.
		request, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", id)
		if err != nil {
			return nil, err
		}
		analysis := request.Value.Analysis
		state := request.Value.State
		if (state != cstore.Ready && state != cstore.NeedsDecision) || analysis == nil ||
			analysis.BaselineID != model.Value.BaselineID || text(analysis.OntologyID) == "" ||
			*analysis.OntologyID == model.Value.ID {
			continue
		}
		passed, err := tickets.PassedTicketReview(ctx, request.Value)
		if err != nil {
			return nil, err
		}
		if passed {
			continue
		}
		differences := []string{}
		if analysis.WorkScope != nil {
			differences = workscope.AdoptedMeaningDifferences(*analysis.WorkScope, *model.Value, statementEvidence)
		}
		basis, err := c.Basis(ctx, project, request.Object)
		if err != nil {
			return nil, err
		}
		var stale []Decision
		for _, decisionID := range request.Value.DecisionIDS {
			decision, err := requireRecord[cstore.Decision](ctx, c.Store, "decisions", decisionID)
			if err != nil {
				return nil, err
			}
			if decision.Value.Basis != basis {
				stale = append(stale, decision)
			}
		}
		if len(differences) == 0 && len(stale) == 0 {
			continue
		}
		for _, earlier := range stale {
			// An earlier invalidation may already have returned a dependent decision to review.
			decision, err := requireRecord[cstore.Decision](ctx, c.Store, "decisions", earlier.Value.ID)
			if err != nil {
				return nil, err
			}
			if decision.Value.Status == cstore.Approved {
				if _, err := putRecord[cstore.Decision](ctx, c.Store, "decisions", reopened(decision.Object, c.Now()), decision.Value.Revision); err != nil {
					return nil, err
				}
			}
			if err := approvals.InvalidateDependents(ctx, projectID, decision.Value.ID, ""); err != nil {
				return nil, err
			}
		}
		current, err := requireRecord[cstore.WorkRequest](ctx, c.Store, "requests", id)
		if err != nil {
			return nil, err
		}
		questions := append([]string{Reconfirm}, differences...)
		for _, decision := range stale {
			questions = append(questions, staleDecision(decision.Value.Title))
		}
		object, _ := request.Object.Object("analysis")
		if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests", current.Object.Clone().
			Set("state", string(cstore.NeedsClarification)).
			Set("analysis", object.Clone().Set("kind", string(cstore.Clarification)).
				Set("uncertainties", joinQuestions(member(object, "uncertainties"), questions))).
			Set("updatedAt", c.Now()), current.Value.Revision); err != nil {
			return nil, err
		}
		if err := c.Store.Audit(ctx, projectID, actorID, "request.meaning_changed", id, c.Now()); err != nil {
			return nil, err
		}
		moved = append(moved, id)
	}
	return moved, nil
}

// reopened is an approved decision returned to review: proposed, with no approver and no frozen
// prerequisites.
func reopened(decision *jsjson.Object, now int64) *jsjson.Object {
	return decision.Clone().Set("status", string(cstore.DecisionStatusProposed)).Set("approvedBy", nil).
		Set("approvedPrerequisites", []any{}).Set("updatedAt", now)
}
