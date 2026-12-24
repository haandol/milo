// Package automation holds the review tiers of Milo pull requests: tier-marked examples, rubric drafting,
// validation and activation, the project's processing mode, the review of each pull request and its tier
// synthesis, the tier display, a human raise, reviewer requests and Milo's merge with qualified approvals. Model
// output and provider data are evidence only; every remote write is receipted and read back.
//
// It is a package of its own because the runs feature already reads the review feature's rules while this
// service works through the runs feature and landing.
package automation

import (
	"context"
	"encoding/json"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Deliveries is what tier processing reads and follows of the delivery service (deliveryhandler.Delivery, see
// DeliveryOf).
type Deliveries interface {
	// Refresh reads the pull request from the provider under the actor's authority and records what it found.
	Refresh(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	// Merged follows an observed merge; first is true only for the observation that recorded it. Its failure
	// changes nothing.
	Merged(ctx context.Context, pull *Pull, first bool)
}

// delivered is the delivery service as Deliveries.
type delivered struct{ delivery *deliveryhandler.Delivery }

func (d delivered) Refresh(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	return d.delivery.Refresh(ctx, actor, projectID, id)
}

func (d delivered) Merged(ctx context.Context, pull *Pull, first bool) {
	if d.delivery.OnMerged != nil {
		_ = d.delivery.OnMerged(ctx, pull, first)
	}
}

// DeliveryOf is the delivery service as tier processing uses it.
func DeliveryOf(delivery *deliveryhandler.Delivery) Deliveries { return delivered{delivery} }

// PullTaskQueue admits the reviews and re-checks tier processing asks for (runshandler.Runs).
type PullTaskQueue interface {
	EnqueuePullTask(ctx context.Context, actor *cstore.User, projectID string, task runshandler.PullTask) (json.RawMessage, error)
}

// Landings is what tier processing asks of landing (landing.Landing).
type Landings interface {
	// Integrates reports whether Milo integrates the pull request's moved target into it itself.
	Integrates(ctx context.Context, project *cstore.Project, pull *Pull) (bool, error)
	// Resolved follows a finished conflict-resolution round.
	Resolved(ctx context.Context, admin *cstore.User, run *cstore.RunsClass) error
	// Repaired follows a finished CI repair round.
	Repaired(ctx context.Context, admin *cstore.User, run *cstore.RunsClass) error
}

var _ Landings = (*landing.Landing)(nil)

// PolicyRef names the rubric revision a validation round belongs to.
type PolicyRef struct {
	ID        string
	ProjectID string
	Revision  float64
}

// Automation is the review feature's tier processing (see the package documentation). Every call between its
// parts goes through its methods; the exported ones are the entry points the routes, the control service and
// the service wiring call.
type Automation struct {
	ctx      *platform.Context
	actions  *projectshandler.Actions
	delivery Deliveries
	runs     PullTaskQueue
	landing  Landings
	tickets  deliveryhandler.TicketWaits

	// PullTasks executes admitted pull request reviews and re-checks for the run scheduler.
	PullTasks *landing.PullTasks
	// OnValidationRound receives each review round of a rubric validation once its case's outcome is
	// recorded, or once the validation ended without recording it, for the agent trace; nil drops them.
	// Observation only: its failure changes nothing.
	OnValidationRound func(ctx context.Context, policy PolicyRef, exampleIDs []string, round runtimeplatform.ModelCallRound) error

	// recordFault fails a record of the pull request before anything of it is written, as a store whose
	// transaction used up its attempts would; nil in production (tests lose a record after its write was
	// confirmed).
	recordFault func(ctx context.Context, changes *jsjson.Object) error
	// unfixedStrength leaves the project's verification strength out of a pull request's judgment; false in
	// production (the replay of the TypeScript recordings, which predate it, sets it).
	unfixedStrength bool
}

// New is the tier processing of the context, refreshing and following pull requests through delivery,
// admitting reviews and re-checks through runs, landing in apply mode through landing and reading the tickets
// feature's ticket waits.
func New(c *platform.Context, delivery Deliveries, runs PullTaskQueue, landings Landings, tickets deliveryhandler.TicketWaits) *Automation {
	a := &Automation{ctx: c, actions: projectshandler.NewActions(c), delivery: delivery, runs: runs, landing: landings,
		tickets: tickets}
	a.PullTasks = landing.NewPullTasks(c, reviewInputs{a})
	return a
}

// reviewInputs are the review inputs a pull request review reads: the active rubric and the adopted model's
// review input.
type reviewInputs struct{ a *Automation }

var _ landing.PullReviewInputs = reviewInputs{}

func (r reviewInputs) ActiveRubric(ctx context.Context, projectID string) (any, error) {
	active, err := r.a.activeRubric(ctx, projectID)
	if err != nil || active == nil {
		return nil, err
	}
	return active.Rubric, nil
}

func (r reviewInputs) Ontology(ctx context.Context, project *cstore.Project, remote *cstore.RemotePull) (any, error) {
	state, err := r.a.ontologyState(ctx, project, remote)
	if err != nil || state.input == nil {
		return nil, err
	}
	return state.input, nil
}
