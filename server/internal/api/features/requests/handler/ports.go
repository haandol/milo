package requestshandler

import (
	"context"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// TicketReviews is the part of the tickets feature's ticket review rules the request services read
// (ticketshandler.Reviews).
type TicketReviews interface {
	// NeedsTicketReview reports whether Milo reviews the request's ticket content: a request a ticket
	// connection took in, not one Milo created, from a tracker that holds tickets.
	NeedsTicketReview(request *cstore.WorkRequest) bool
	// PassedTicketReview reports whether the request is a ticket request whose content has a passed review that
	// no person withdrew.
	PassedTicketReview(ctx context.Context, request *cstore.WorkRequest) (bool, error)
	// MiloCausedReview reports, writing nothing, whether ReopenMiloCausedReview would reopen the request's review.
	MiloCausedReview(ctx context.Context, request *cstore.WorkRequest) (bool, error)
	// ReopenMiloCausedReview withdraws, in the caller's transaction, the failed review of a ticket request
	// waiting for clarification when it asks the requester nothing (only Milo's own causes are open), so its
	// content is reviewed again without an edit; it answers whether it did.
	ReopenMiloCausedReview(ctx context.Context, request *cstore.WorkRequest) (bool, error)
}

// Approvals is the part of the projects feature's decision approval rules the request services call
// (projectshandler.Approvals). Every call runs in the caller's transaction.
type Approvals interface {
	// ApprovedDecisions freezes the approved decisions with the ids and every prerequisite they rest on,
	// ordered by id; a decision that is not approved, or whose scope, approved prerequisites or (with
	// requireAdoptions) adoptions no longer hold, fails.
	ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error)
	// AssertAcyclicDecision refuses prerequisites that would make the decision depend on itself
	// (invalid_input) or that name a decision of another project (not_found).
	AssertAcyclicDecision(ctx context.Context, projectID, id string, prerequisites []string) error
	// InvalidateDependents returns the decisions that depend on the decision, transitively, to review,
	// sends their requests back to decision and fences their work but that of producingRunID (empty for
	// none: the request services' invalidations are produced by no run).
	InvalidateDependents(ctx context.Context, projectID, id, producingRunID string) error
	// RequestDecisionsReady reports whether the request's decisions are approved, still hold and cover its
	// analysed scope; record is the request as stored.
	RequestDecisionsReady(ctx context.Context, request *cstore.WorkRequest, record *jsjson.Object) (bool, error)
}
