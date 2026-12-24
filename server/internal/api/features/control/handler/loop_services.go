package controlhandler

import (
	"context"
	"encoding/json"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	observabilityhandler "github.com/haandol/milo/server/internal/api/features/observability/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Pull is a pull request record as the delivery and review services read and answer it.
type Pull = deliveryhandler.Pull

// Runs is what the loop asks of the runs service: the admission of a request's next task or a project's
// preparation.
type Runs interface {
	Enqueue(ctx context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, requestID *string,
		options runshandler.EnqueueOptions) (json.RawMessage, error)
}

// Intake is what the loop asks of the tickets feature's intake: the periodic poll of a tracker connection.
type Intake interface {
	PollScheduled(ctx context.Context, id string, until int64, landing ticketshandler.PollLanding) (int, error)
}

// Delivery is what the loop asks of the delivery service: the read-back of publications and commits whose
// answer was unclear, and the read of a pull request from its provider.
type Delivery interface {
	SettleBaseline(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	SettleImprovement(ctx context.Context, actor *cstore.User, projectID, runID string) (*Pull, error)
	SettleRun(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	SettleCommit(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	Refresh(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	Publishing(runID string) bool
}

// Automation is what the loop asks of the review automation service: tier processing, merges, the provider
// merge queue and the withdrawal of what a processing mode no longer allows.
type Automation interface {
	CancelQueued(ctx context.Context, actor *cstore.User, projectID, id string) error
	StopQueued(ctx context.Context, actor *cstore.User, projectID string, only map[string]bool) error
	WithdrawAllDisallowed(ctx context.Context, actor *cstore.User, projectID string) error
	Reconciler(ctx context.Context, pull *Pull) (*cstore.User, error)
	IsCurrent(ctx context.Context, pull *Pull) (bool, error)
	Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	ShowAdministered(ctx context.Context, id string, missing bool) error
	Merge(ctx context.Context, actor *cstore.User, projectID, id string) (*Pull, error)
	Voided(ctx context.Context, pull *Pull, project *cstore.Project) (bool, error)
	WithdrawVoided(ctx context.Context, actor *cstore.User, projectID, id string) error
	Unheld(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error)
	Unruled(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error)
}

// Landing is what the loop asks of landing in apply mode: one more step toward merging a pull request.
type Landing interface {
	Consider(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *Pull) error
}

// Baselines is what the loop asks of the profile feature's baselines: a renewal after merged Milo changes and
// the renewal of a relocated business model.
type Baselines interface {
	AdoptOntology(ctx context.Context, actor *cstore.User, projectID, id string, revision int64,
		mode profilehandler.OntologyAdoptionMode) (json.RawMessage, error)
	RenewAfterMerge(ctx context.Context, actor *cstore.User, projectID, id string) (json.RawMessage, error)
}

// Evolutions is what the loop asks of the factory loop's evolutions: the review a signal on a request
// iteration starts.
type Evolutions interface {
	RequestReview(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error)
}

// Benchmarks is what the loop asks of the factory loop's benchmarks: the next replay of running comparisons.
type Benchmarks interface {
	Advance(ctx context.Context, projectID *string) error
}

// Telemetry is what the loop asks of the factory telemetry: the gauges it reads beside the loop.
type Telemetry interface {
	Snapshot(ctx context.Context) error
}

// FactoryDefinitions is what the loop asks of the profile feature's factory definitions: the read of every
// project's repository definitions, beside the loop.
type FactoryDefinitions interface {
	ObserveAll(ctx context.Context, until float64) error
}

// TicketWriteBack is what the loop asks of the tickets feature's write-back, beside the loop.
type TicketWriteBack interface {
	ReconcileAll(ctx context.Context, until float64) error
}

// TicketReconciliation is what the loop asks of the tickets feature's reconciliation: the re-read of the
// tickets of waiting and running work.
type TicketReconciliation interface {
	ReconcileAll(ctx context.Context) error
}

// PatternPeriods is what the loop asks of the factory loop's pattern periods: the pattern reviews whose slot
// came.
type PatternPeriods interface {
	Due(ctx context.Context) error
}

// LoopServices are the services a control loop drives, and the rules of other features it reads.
type LoopServices struct {
	Runs                 Runs
	Intake               Intake
	Delivery             Delivery
	Automation           Automation
	Landing              Landing
	Baselines            Baselines
	Evolutions           Evolutions
	Benchmarks           Benchmarks
	Telemetry            Telemetry
	FactoryDefinitions   FactoryDefinitions
	Tickets              TicketWriteBack
	TicketReconciliation TicketReconciliation
	PatternPeriods       PatternPeriods
	// TicketReviews are the tickets feature's ticket review rules.
	TicketReviews requestshandler.TicketReviews
	// TicketWaits are the tickets feature's ticket wait rule.
	TicketWaits deliveryhandler.TicketWaits
	// Approvals are the projects feature's decision approval rules, as the request rules call them.
	Approvals requestshandler.Approvals
}

// The services the server composes satisfy the loop's ports.
var (
	_ Runs                 = (*runshandler.Runs)(nil)
	_ Intake               = (*ticketshandler.Intake)(nil)
	_ Delivery             = (*deliveryhandler.Delivery)(nil)
	_ Automation           = (*automation.Automation)(nil)
	_ Landing              = (*landing.Landing)(nil)
	_ Baselines            = (*profilehandler.Baselines)(nil)
	_ Evolutions           = (*factoryloophandler.Evolutions)(nil)
	_ Benchmarks           = (*factoryloophandler.Benchmarks)(nil)
	_ Telemetry            = (*observabilityhandler.FactoryTelemetry)(nil)
	_ FactoryDefinitions   = (*profilehandler.FactoryDefinitions)(nil)
	_ TicketWriteBack      = (*ticketshandler.TicketWriteBack)(nil)
	_ TicketReconciliation = (*ticketshandler.TicketReconciliation)(nil)
	_ PatternPeriods       = (*factoryloophandler.PatternPeriods)(nil)
)
