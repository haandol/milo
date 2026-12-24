// Package services composes the API's feature services over one platform context, as the HTTP API and the
// long-lived worker share them without sharing a serving process. Each feature names what it needs of another
// as a port or a hook; New connects every one of them, so the features stay independent of each other and the
// composition is written once.
package services

import (
	"context"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	observabilityhandler "github.com/haandol/milo/server/internal/api/features/observability/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Services are the composed feature services of one context.
type Services struct {
	Ctx              *platform.Context
	Approvals        *projectshandler.Approvals
	Projects         *projectshandler.Projects
	Requests         *requestshandler.Requests
	Runs             *runshandler.Runs
	Baselines        *profilehandler.Baselines
	Intake           *ticketshandler.Intake
	Delivery         *deliveryhandler.Delivery
	Landing          *landing.Landing
	Automation       *automation.Automation
	Evolutions       *factoryloophandler.Evolutions
	PatternPeriods   *factoryloophandler.PatternPeriods
	Improvements     *factoryloophandler.Improvements
	EvaluationCases  *factoryloophandler.EvaluationCases
	Benchmarks       *factoryloophandler.Benchmarks
	Dashboard        *observabilityhandler.Dashboard
	FactoryTelemetry *observabilityhandler.FactoryTelemetry
	// Canary is the factory canary a scheduled dispatcher pass runs while the installation names its project.
	Canary               *observabilityhandler.Canary
	FactoryDefinitions   *profilehandler.FactoryDefinitions
	FactoryDrafts        *profilehandler.FactoryDrafts
	Tickets              *ticketshandler.TicketWriteBack
	TicketReconciliation *ticketshandler.TicketReconciliation
	TrackerReads         *ticketshandler.TrackerReads
	// Loop is the control loop over the services; Reconcile runs one pass of it.
	Loop *controlhandler.Loop
	// LoopServices are the services and rules Loop drives, as New connected them.
	LoopServices controlhandler.LoopServices
}

// NewContext is the platform context of the dependencies with the requests feature's decision basis, which
// every feature's basis check rests on; one given in the dependencies is kept.
func NewContext(dependencies platform.Dependencies) (*platform.Context, error) {
	if dependencies.DecisionBasis == nil {
		dependencies.DecisionBasis = requestshandler.RelevantDecisionBasis
	}
	return platform.NewContext(dependencies)
}

// New composes every feature service over the context, which NewContext makes, and connects each port and
// hook: a run's end, rounds and merges reach the factory telemetry, a merge keeps its evaluation cases, a run
// change is published, an improvement request is presented and evaluated, benchmark replays advance their
// comparisons, removed and changed tickets reach the ticket reconciliation, and pull request tasks run through
// review automation.
func New(c *platform.Context) (*Services, error) {
	s := &Services{Ctx: c}
	waits := ticketshandler.Waits{Ctx: c}
	reviews := ticketshandler.Reviews{Ctx: c}
	s.Approvals = projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c})
	reconfirm := func(ctx context.Context, projectID, actorID string) error {
		_, err := requestshandler.RequireMeaningReconfirmation(ctx, c, reviews, s.Approvals, projectID, actorID, nil)
		return err
	}

	s.Projects = projectshandler.NewProjects(c, s.Approvals)
	s.Requests = requestshandler.NewRequests(c, reviews, s.Approvals)
	s.Runs = runshandler.NewRuns(c, s.Approvals, reviewhandler.AcceptReview)
	s.Baselines = profilehandler.NewBaselines(c, profilehandler.BaselinePorts{
		ReconfirmMeaning: reconfirm,
		LatestAdoption: func(ctx context.Context, projectID string) (*jsjson.Object, error) {
			latest, err := requestshandler.LatestAdoption(ctx, c.Store, projectID)
			if err != nil || latest == nil {
				return nil, err
			}
			return latest.Object, nil
		},
	})
	s.Intake = ticketshandler.NewIntake(c)
	s.Delivery = deliveryhandler.NewDelivery(c, s.Approvals, waits)
	s.Benchmarks = factoryloophandler.NewBenchmarks(c)
	s.Evolutions = factoryloophandler.NewEvolutions(c, factoryloophandler.EvolutionPorts{
		Runs:       s.Runs,
		Benchmarks: s.Benchmarks,
		Review: factoryloophandler.ReviewRules{
			EvidenceDigest:        reviewhandler.ReviewEvidenceDigest,
			ExactTarget:           reviewhandler.ExactTarget,
			ReviewOwner:           reviewhandler.ReviewOwner,
			AssertReviewAdmission: reviewhandler.AssertReviewAdmission,
		},
		Approvals:             s.Approvals,
		MeaningReconfirmation: reconfirm,
	})
	s.Improvements = factoryloophandler.NewImprovements(c, s.Evolutions, s.Benchmarks, improvementDelivery{s.Delivery}, s.Runs)
	s.Landing = landing.NewLanding(c, s.Delivery, s.Runs, waits)
	s.Automation = automation.New(c, automation.DeliveryOf(s.Delivery), s.Runs, s.Landing, waits)
	s.PatternPeriods = factoryloophandler.NewPatternPeriods(c, s.Evolutions, s.Improvements)
	s.EvaluationCases = factoryloophandler.NewEvaluationCases(c)
	s.Dashboard = observabilityhandler.NewDashboard(c)
	s.FactoryDefinitions = profilehandler.NewFactoryDefinitions(c, s.Projects, pullRefresher{s.Delivery},
		factoryloophandler.NewFactoryLoopDefinitions(c))
	s.FactoryDrafts = profilehandler.NewFactoryDrafts(c)
	s.Tickets = ticketshandler.NewTicketWriteBack(c)
	s.TicketReconciliation = ticketshandler.NewTicketReconciliation(c, s.Runs)
	s.TrackerReads = ticketshandler.NewTrackerReads(c, s.Intake, s.TicketReconciliation)
	s.FactoryTelemetry = observabilityhandler.NewFactoryTelemetry(c)
	s.Canary = observabilityhandler.NewCanary(c, s.Requests)
	s.connect()
	s.LoopServices = controlhandler.LoopServices{
		Runs:                 s.Runs,
		Intake:               s.Intake,
		Delivery:             s.Delivery,
		Automation:           s.Automation,
		Landing:              s.Landing,
		Baselines:            s.Baselines,
		Evolutions:           s.Evolutions,
		Benchmarks:           s.Benchmarks,
		Telemetry:            s.FactoryTelemetry,
		FactoryDefinitions:   s.FactoryDefinitions,
		Tickets:              s.Tickets,
		TicketReconciliation: s.TicketReconciliation,
		PatternPeriods:       s.PatternPeriods,
		TicketReviews:        reviews,
		TicketWaits:          waits,
		Approvals:            s.Approvals,
	}
	s.Loop = controlhandler.NewLoop(c, s.LoopServices)
	return s, nil
}

// connect sets the hooks each feature leaves to the composition.
func (s *Services) connect() {
	c, runs, delivery, telemetry := s.Ctx, s.Runs, s.Delivery, s.FactoryTelemetry
	runs.BeforeRetry = func(ctx context.Context, run *cstore.RunsClass) (bool, error) {
		failed, err := s.TicketReconciliation.BeforeStart(ctx, []*cstore.RunsClass{run})
		return len(failed) == 0, err
	}
	s.Intake.OnRemoved = s.TicketReconciliation.Removed
	s.Benchmarks.OnFinished = func(ctx context.Context, benchmark *cstore.Benchmark) error {
		return s.Improvements.Compared(ctx, benchmark, false)
	}
	runs.OnImprovementEvaluation = s.Improvements.Evaluate
	runs.OnEnded = telemetry.RunEnded
	// Every write that ends a run, through whichever feature, writes the run's cost line once it committed.
	c.RunEnded = telemetry.RunCost
	// A run that waited for its publication ends with the write recording it; no execution stopped there.
	delivery.OnEnded = func(run *deliveryhandler.Run) {
		telemetry.RunEnded(run.Value, nil, float64(len(run.Value.Attempts)), true, true)
	}
	runs.OnRound = telemetry.RoundRecorded
	s.Automation.OnValidationRound = func(ctx context.Context, policy automation.PolicyRef, exampleIDs []string,
		round runtimeplatform.ModelCallRound) error {
		return telemetry.ValidationRound(ctx, policy.ProjectID, policy.ID, policy.Revision, exampleIDs, round)
	}
	runs.OnReviewCollected = func(ctx context.Context, round runtimeplatform.ModelCallRound) error {
		s.Automation.TraceCollectedReview(ctx, round)
		return nil
	}
	runs.OnBenchmark = func(ctx context.Context, run *cstore.RunsClass) error {
		if err := s.Benchmarks.Record(ctx, run); err != nil {
			return err
		}
		return s.Benchmarks.Advance(ctx, &run.ProjectID)
	}
	delivery.OnMerged = func(ctx context.Context, pull *deliveryhandler.Pull, first bool) error {
		// The merge is counted once, when it is first recorded; keeping its cases is idempotent and may repeat.
		if first {
			telemetry.Merged(pull.Value)
		}
		// Who merged, and whether the tier's approvals were met, is recorded once and never blocks the follow-up.
		_ = s.Automation.RecordMerge(ctx, pull)
		_, err := s.EvaluationCases.Preserve(ctx, pull.Value)
		return err
	}
	delivery.OnFlaky = func(pull *deliveryhandler.Pull, added int) { telemetry.FlakyCI(pull.Value, added) }
	runs.OnChange = func(ctx context.Context, run *cstore.RunsClass) error {
		// An improvement request is presented as its own pull request once its build or evaluation ended it.
		if run.Improvement != nil {
			return s.Improvements.Presented(ctx, run.ID)
		}
		actor, err := c.User(ctx, run.ActorID)
		if err != nil {
			return err
		}
		_, err = delivery.PublishRun(ctx, actor, run.ProjectID, run.ID)
		return err
	}
	delivery.ReleaseTierLabel = s.Automation.ReleaseTierLabel
	runs.PullTasks = s.Automation.PullTasks
	runs.OnPullTask = s.Automation.AfterPullTask
}

// Reconcile runs one pass of the control loop over every project (see controlhandler.Loop.Pass).
func (s *Services) Reconcile(ctx context.Context) error {
	return s.Loop.Pass(ctx, nil, controlhandler.PassOptions{})
}

// Tick admits and starts the queued work this process may run, then runs one pass of the control loop.
func (s *Services) Tick(ctx context.Context) error {
	if err := s.Runs.Tick(ctx); err != nil {
		return err
	}
	return s.Reconcile(ctx)
}

// Close stops this process's admission and waits for the executions it runs.
func (s *Services) Close(ctx context.Context) error { return s.Runs.Close(ctx) }
