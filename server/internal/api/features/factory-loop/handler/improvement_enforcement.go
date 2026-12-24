package factoryloophandler

import (
	"cmp"
	"context"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/cause"
)

// CheckRequiredCauses are the causes a guidance sentence no longer answers in a project, in the order their
// batches were activated: a cause an activated batch (still active, rolled back or superseded) enforced by a
// point of guidance only, which then recurred in at least cause.PatternMinRequests different logical requests
// of work under the batch's definition, unless a batch activated later enforces a point of that cause by a
// check.
func CheckRequiredCauses(ctx context.Context, c *platform.Context, projectID string) ([]cstore.Cause, error) {
	runs, err := listed[cstore.RunsClass](ctx, c.Store, "runs", &projectID)
	if err != nil {
		return nil, err
	}
	batches := improvementBatches(runs)
	if len(batches) == 0 {
		return []cstore.Cause{}, nil
	}
	evolutions, err := listed[cstore.Evolution](ctx, c.Store, "evolutions", &projectID)
	if err != nil {
		return nil, err
	}
	pulls, err := listed[cstore.PullsClass](ctx, c.Store, "pulls", &projectID)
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
	activated := activatedBatches(batches, evolutions, pulls)
	slices.SortStableFunc(activated, func(a, b activatedBatch) int { return cmp.Compare(a.at, b.at) })
	byID := requestsByID(requests)
	result := []cstore.Cause{}
	for i, item := range activated {
		found := recurred(item.batch, item.evolution, reviews, byID)
		for _, point := range item.batch.Improvement.Points {
			if factoryloopdomain.EnforcementOf(point) != cstore.Guidance || len(found[point.Cause]) < cause.PatternMinRequests ||
				slices.Contains(result, point.Cause) {
				continue
			}
			answered := slices.ContainsFunc(activated[i+1:], func(later activatedBatch) bool {
				return slices.ContainsFunc(later.batch.Improvement.Points, func(other cstore.ImprovementPoint) bool {
					return other.Cause == point.Cause && factoryloopdomain.EnforcementOf(other) != cstore.Guidance
				})
			})
			if !answered {
				result = append(result, point.Cause)
			}
		}
	}
	return result, nil
}

// activatedBatch is an improvement batch whose bundle was adopted, in the state it is in, with its bundle and
// when that was activated.
type activatedBatch struct {
	batch     *cstore.RunsClass
	evolution *cstore.Evolution
	state     factoryloopdomain.BatchState
	at        float64
}

// activatedBatches are the improvement runs among runs that an adopted bundle activated and that are still
// active, rolled back or superseded, in the order of runs.
func activatedBatches(runs []*cstore.RunsClass, evolutions []*cstore.Evolution, pulls []*cstore.PullsClass) []activatedBatch {
	byID := map[string]*cstore.Evolution{}
	for _, evolution := range evolutions {
		if _, seen := byID[evolution.ID]; !seen {
			byID[evolution.ID] = evolution
		}
	}
	pullValues := values(pulls)
	var out []activatedBatch
	for _, batch := range runs {
		if !factoryloopdomain.IsImprovementRun(batch) || batch.Improvement.EvolutionID == nil {
			continue
		}
		evolution, ok := byID[*batch.Improvement.EvolutionID]
		if !ok || evolution.Status != cstore.EvolutionStatusAdopted {
			continue
		}
		state := factoryloopdomain.StateOfBatch(batch, pullValues, map[string]cstore.Evolution{evolution.ID: *evolution})
		if state != factoryloopdomain.BatchAdopted && state != factoryloopdomain.BatchRolledBack && state != factoryloopdomain.BatchSuperseded {
			continue
		}
		out = append(out, activatedBatch{batch: batch, evolution: evolution, state: state, at: factoryloopdomain.ActivatedAt(evolution)})
	}
	return out
}

// requestsByID are the requests by their ids.
func requestsByID(requests []*cstore.WorkRequest) map[string]*cstore.WorkRequest {
	byID := make(map[string]*cstore.WorkRequest, len(requests))
	for _, request := range requests {
		if _, seen := byID[request.ID]; !seen {
			byID[request.ID] = request
		}
	}
	return byID
}
