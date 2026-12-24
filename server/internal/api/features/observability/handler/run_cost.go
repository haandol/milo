package observabilityhandler

import (
	"context"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/runcost"
)

// RunCost writes the `run.cost` operational log line of a run whose end was just committed: its project,
// request, source ticket and run, kind and model, its cumulative tokens and active time, the four prices and
// the estimate the end froze (the installation's current prices and no estimate when none was frozen), whether
// it is canary work (see inCanary), and the plain owning ADR paths of its request's approved decisions. A run that ends again
// after resuming writes another line with its new totals, so the last line of each run is its cost. Milo adds
// nothing up; Logs Insights does. Logging never changes the run, and a read that fails only leaves its part out.
func (f *FactoryTelemetry) RunCost(ctx context.Context, run *cstore.RunsClass) {
	c := f.ctx
	if !c.Logging() {
		return
	}
	input, cached, output := runcost.Tokens(run)
	at := float64(c.Now())
	cost := &platform.CostLog{Kind: string(run.Kind), InputTokens: input, CachedInputTokens: cached,
		OutputTokens: output, Prices: c.Prices}
	if run.Model != nil {
		cost.Model = *run.Model
	}
	if estimate := run.CostEstimate; estimate != nil {
		at = estimate.At
		usd := estimate.Usd
		cost.USD = &usd
		cost.Prices = runcost.Prices{InputPerMillion: &estimate.Prices.InputPerMillion,
			CachedInputPerMillion: &estimate.Prices.CachedInputPerMillion,
			OutputPerMillion:      &estimate.Prices.OutputPerMillion, RuntimePerHour: &estimate.Prices.RuntimePerHour}
	}
	cost.ActiveMS = budget.EndedActiveMS(run, at)
	keys := platform.LogKeys{ProjectID: run.ProjectID, RunID: run.ID, Cost: cost}
	if run.RequestID != nil && *run.RequestID != "" {
		keys.RequestID = *run.RequestID
		if request, err := getValue[cstore.WorkRequest](ctx, c, "requests", *run.RequestID); err == nil && request != nil {
			if ticket, ok := request.Ticket.Get(); ok && ticket.Identifier != nil {
				keys.Ticket = *ticket.Identifier
			}
			cost.Canary = inCanary(ctx, c, request)
		}
		if decisions, _, err := listed[cstore.Decision](ctx, c.Store, "decisions", &run.ProjectID); err == nil {
			own := []cstore.Decision{}
			for _, decision := range decisions {
				if decision.RequestID == *run.RequestID {
					own = append(own, *decision)
				}
			}
			cost.ADRPaths = runcost.OwnerPaths(own)
		}
	}
	c.Log("run.cost", keys)
}

// LineageMax is the most parent links inCanary follows from a request. A split or discovered request's parent
// has no parent, so the walk never needs more than one; the bound only keeps a malformed chain finite.
const LineageMax = 8

// inCanary reports whether the request is canary work: it, or a request it was split from or discovered in (its
// `parentId`, which subtasks and discovered work both name), is a factory canary's request. The walk follows at
// most LineageMax parents and ends at a request it already saw or one it cannot read, which is not canary work.
func inCanary(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) bool {
	seen := map[string]bool{}
	for step := 0; request != nil && !seen[request.ID]; step++ {
		if request.Canary != nil {
			return true
		}
		parent, ok := request.ParentID.Get()
		if !ok || parent == "" || step == LineageMax {
			return false
		}
		seen[request.ID] = true
		next, err := getValue[cstore.WorkRequest](ctx, c, "requests", parent)
		if err != nil {
			return false
		}
		request = next
	}
	return false
}
