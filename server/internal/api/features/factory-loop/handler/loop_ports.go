package factoryloophandler

import (
	"context"
	"encoding/json"

	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ReviewWork names the review revision a review or candidate job works from.
type ReviewWork = runsdomain.ReviewWork

// Runs is the part of the runs service the evolutions and the improvement requests call. Each call runs outside
// any transaction of theirs and answers the run as stored.
type Runs interface {
	// Enqueue queues work of the kind for the request (nil for none) under the actor's current authority, or
	// answers the work already queued for it.
	Enqueue(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, requestID *string, review ReviewWork) (json.RawMessage, error)
	// Cancel stops the run at the revision the actor saw.
	Cancel(ctx context.Context, actor *cstore.User, projectID, runID string, revision float64) (json.RawMessage, error)
}

// ImprovementDelivery is the part of the delivery service the improvement requests call.
type ImprovementDelivery interface {
	// PublishImprovement presents the decided improvement request as its one pull request.
	PublishImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) error
	// EndsWithBatch reports whether a publication of the batch whose outcome is unclear may end with the batch,
	// as a read right before the end shows it.
	EndsWithBatch(ctx context.Context, receipt *cstore.Operation) (bool, error)
}

// ReviewRules are the review feature's rules the evolutions follow (the review feature imports the projects
// feature, which imports this one, so they are passed in).
type ReviewRules struct {
	// EvidenceDigest is the digest of a review's evidence as stored.
	EvidenceDigest func(evidence *jsjson.Object) string
	// ExactTarget is the record a bundle target names, exactly at its revision and digest.
	ExactTarget func(ctx context.Context, c *platform.Context, projectID string, ref cstore.EvolutionTarget) (*jsjson.Object, error)
	// ReviewOwner is the project whose review the actor owns: its request's, which the actor must own, or the
	// project the actor administers.
	ReviewOwner func(ctx context.Context, c *platform.Context, actorID string, review *cstore.Review) (*cstore.Project, error)
	// AssertReviewAdmission refuses a review before any source read or model dispatch.
	AssertReviewAdmission func(ctx context.Context, c *platform.Context, actorID string, review *cstore.Review) error
}

// DecisionApprovals are the projects feature's decision approval rules the activation follows (the projects
// feature imports this one, so they are passed in). Every call runs in the caller's transaction.
type DecisionApprovals interface {
	// ApprovedDecisions freezes the approved decisions with the ids and every prerequisite, ordered by id.
	ApprovedDecisions(ctx context.Context, projectID string, ids []string, requireAdoptions bool) ([]cstore.FrozenDecision, error)
	// RequestDecisionsReady reports whether the request's decisions are approved, still hold and cover its scope;
	// record is the request as stored.
	RequestDecisionsReady(ctx context.Context, request *cstore.WorkRequest, record *jsjson.Object) (bool, error)
}

// EvolutionPorts are what the evolutions work with beyond the context.
type EvolutionPorts struct {
	Runs       Runs
	Benchmarks *Benchmarks
	Review     ReviewRules
	Approvals  DecisionApprovals
	// MeaningReconfirmation moves the project's requests whose analysis or decisions rest on meaning the
	// activated model states differently to confirmation, as the actor, inside the caller's transaction (the
	// requests feature's rule, with its ticket and approval ports).
	MeaningReconfirmation func(ctx context.Context, projectID, actorID string) error
	// NewID makes the UUIDs of the records and claims the evolutions and improvement requests create; nil is
	// platform.RandomUUID.
	NewID func() (string, error)
}
