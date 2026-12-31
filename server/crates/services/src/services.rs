//! The composition of the feature services.

use std::sync::Arc;

use automation::Automation;
use base::Result;
use control_loop::{Loop, LoopServices, PassOptions};
use ctx::Ctx;
use delivery::Delivery;
use futures::FutureExt;
use landing::Landing;
use loop_evolutions::{Benchmarks, EvolutionPorts, Evolutions};
use loop_improvements::{Improvements, PatternPeriods};
use loop_records::{EvaluationCases, FactoryLoopDefinitions};
use observability::{Canary, Dashboard, FactoryTelemetry};
use platform::{Context, Dependencies, random_uuid};
use profile::{Baselines, FactoryDefinitions, FactoryDrafts, ReconfirmMeaning};
use projects::{DecisionApprovals, Projects};
use requests::{Requests, relevant_decision_basis, require_meaning_reconfirmation};
use runs::Runs;
use tickets::{Intake, Reviews, TicketReconciliation, TicketWriteBack, TrackerReads};

use crate::delivery_port::DeliveryPort;
use crate::followers::Followers;
use crate::review_rules::Reviewing;

/// The composed feature services of one context.
pub struct Services {
    pub context: Arc<Context>,
    pub approvals: Arc<DecisionApprovals>,
    pub projects: Arc<Projects>,
    pub requests: Arc<Requests>,
    pub runs: Arc<Runs>,
    pub baselines: Arc<Baselines>,
    pub intake: Arc<Intake>,
    pub delivery: Arc<Delivery>,
    pub landing: Arc<Landing>,
    pub automation: Arc<Automation>,
    pub evolutions: Arc<Evolutions>,
    pub pattern_periods: Arc<PatternPeriods>,
    pub improvements: Arc<Improvements>,
    pub evaluation_cases: Arc<EvaluationCases>,
    pub benchmarks: Arc<Benchmarks>,
    pub dashboard: Arc<Dashboard>,
    pub factory_telemetry: Arc<FactoryTelemetry>,
    /// The factory canary a scheduled dispatcher pass runs while the installation names its project.
    pub canary: Arc<Canary>,
    pub factory_definitions: Arc<FactoryDefinitions>,
    pub factory_drafts: Arc<FactoryDrafts>,
    pub ticket_write_back: Arc<TicketWriteBack>,
    pub ticket_reconciliation: Arc<TicketReconciliation>,
    pub tracker_reads: Arc<TrackerReads>,
    pub control_loop: Arc<Loop>,
    /// What the control loop drives.
    pub loop_services: LoopServices,
    /// The one strong reference to the observer the features hold weakly.
    #[doc(hidden)]
    pub followers: Arc<Followers>,
}

/// The context of the dependencies with the requests feature's decision basis, which every feature's check of a basis
/// rests on; one the dependencies give is kept.
pub fn new_context(dependencies: Dependencies) -> Result<Arc<Context>> {
    let decision_basis = dependencies.decision_basis.clone();
    let decision_basis = decision_basis.unwrap_or_else(|| Arc::new(relevant_decision_basis));
    let context = Context::new(Dependencies { decision_basis: Some(decision_basis), ..dependencies })?;
    Ok(Arc::new(context))
}

impl Services {
    /// Composes every feature service over the context, which [`new_context`] makes, and connects what each leaves to the
    /// composition (see the crate's documentation).
    pub fn new(context: Arc<Context>) -> Services {
        let approvals = Arc::new(DecisionApprovals::new(context.clone()));
        let reconfirm_meaning = reconfirmation(context.clone(), approvals.clone());
        let ticket_reviews = Arc::new(Reviews(context.clone()));
        let projects = Arc::new(Projects::new(context.clone()));
        let requests = Arc::new(Requests::new(context.clone(), ticket_reviews, approvals.clone()));
        let runs = Runs::new(context.clone(), approvals.clone());
        let baselines = Arc::new(Baselines::new(context.clone(), reconfirm_meaning.clone()));
        let ticket_reconciliation = Arc::new(TicketReconciliation::new(context.clone(), runs.clone()));
        let intake = Arc::new(Intake::new(context.clone(), Some(ticket_reconciliation.clone())));
        // The runs answer which requests wait for their ticket.
        let delivery = Arc::new(Delivery::new(context.clone(), approvals.clone(), runs.clone()));
        let delivery_port = Arc::new(DeliveryPort { context: context.clone(), delivery: delivery.clone() });
        let benchmarks = Arc::new(Benchmarks::new(context.clone()));
        let evolution_ports = EvolutionPorts {
            runs: runs.clone(),
            benchmarks: benchmarks.clone(),
            review: Arc::new(Reviewing(context.clone())),
            approvals: approvals.clone(),
            reconfirm_meaning,
            new_id: Arc::new(random_uuid),
        };
        let evolutions = Arc::new(Evolutions::new(context.clone(), evolution_ports));
        let improvements = Arc::new(Improvements::new(
            context.clone(),
            evolutions.clone(),
            benchmarks.clone(),
            delivery_port.clone(),
            runs.clone(),
        ));
        let landing = Arc::new(Landing::new(context.clone(), delivery.clone(), runs.clone(), runs.clone()));
        let automation = Arc::new(Automation::new(
            context.clone(),
            delivery.clone(),
            runs.clone(),
            landing.clone(),
            runs.clone(),
        ));
        let pattern_periods =
            Arc::new(PatternPeriods::new(context.clone(), evolutions.clone(), improvements.clone()));
        let evaluation_cases = Arc::new(EvaluationCases::new(context.clone()));
        let factory_definitions = Arc::new(FactoryDefinitions::new(
            context.clone(),
            projects.clone(),
            delivery_port,
            Arc::new(FactoryLoopDefinitions::new(context.clone())),
        ));
        let ticket_write_back = Arc::new(TicketWriteBack::new(context.clone()));
        let tracker_reads = TrackerReads::new(context.clone(), intake.clone(), ticket_reconciliation.clone());
        let factory_telemetry = Arc::new(FactoryTelemetry::new(context.clone()));

        let followers = Arc::new(Followers {
            context: context.clone(),
            delivery: delivery.clone(),
            automation: automation.clone(),
            improvements: improvements.clone(),
            benchmarks: benchmarks.clone(),
            evaluation_cases: evaluation_cases.clone(),
            telemetry: factory_telemetry.clone(),
            ticket_reconciliation: ticket_reconciliation.clone(),
        });
        let observer = Arc::downgrade(&followers);
        runs.follow(observer.clone());
        delivery.observe(observer.clone());
        automation.observe_validations(observer);
        runs.run_pull_tasks_with(automation.pull_tasks.clone());
        let observer = Arc::downgrade(&improvements);
        benchmarks.observe(observer);
        // Every write that ends a run, through whichever feature, writes the run's cost line once it committed.
        let observer = Arc::downgrade(&factory_telemetry);
        context.observe_run_ends(observer);

        let loop_services = LoopServices {
            runs: runs.clone(),
            intake: intake.clone(),
            delivery: delivery.clone(),
            automation: automation.clone(),
            landing: landing.clone(),
            baselines: baselines.clone(),
            evolutions: evolutions.clone(),
            benchmarks: benchmarks.clone(),
            telemetry: factory_telemetry.clone(),
            factory_definitions: factory_definitions.clone(),
            ticket_write_back: ticket_write_back.clone(),
            ticket_reconciliation: ticket_reconciliation.clone(),
            pattern_periods: pattern_periods.clone(),
            ticket_waits: runs.clone(),
            approvals: approvals.clone(),
        };
        Services {
            dashboard: Arc::new(Dashboard::new(context.clone())),
            canary: Arc::new(Canary::new(context.clone(), requests.clone())),
            factory_drafts: Arc::new(FactoryDrafts::new(context.clone())),
            tracker_reads: Arc::new(tracker_reads),
            control_loop: Arc::new(Loop::new(context.clone(), loop_services.clone())),
            context,
            approvals,
            projects,
            requests,
            runs,
            baselines,
            intake,
            delivery,
            landing,
            automation,
            evolutions,
            pattern_periods,
            improvements,
            evaluation_cases,
            benchmarks,
            factory_telemetry,
            factory_definitions,
            ticket_write_back,
            ticket_reconciliation,
            loop_services,
            followers,
        }
    }

    /// Runs one pass of the control loop over every project (see [`Loop::pass`]).
    pub async fn reconcile(&self, ctx: &Ctx) -> Result<()> {
        self.control_loop.pass(ctx, None, PassOptions::default()).await
    }

    /// Admits and starts the queued work this process may run, then runs one pass of the control loop.
    pub async fn tick(&self, ctx: &Ctx) -> Result<()> {
        self.runs.tick(ctx).await?;
        self.reconcile(ctx).await
    }

    /// Stops this process's admission and waits for the executions it runs.
    pub async fn close(&self, ctx: &Ctx) -> Result<()> {
        self.runs.close(ctx).await
    }
}

/// The rule that sends every request of a project whose meaning an adoption changed back to confirmation.
fn reconfirmation(context: Arc<Context>, approvals: Arc<DecisionApprovals>) -> ReconfirmMeaning {
    let tickets = Arc::new(Reviews(context.clone()));
    Arc::new(move |ctx, project_id, actor_id| {
        let (context, tickets, approvals) = (context.clone(), tickets.clone(), approvals.clone());
        async move {
            require_meaning_reconfirmation(ctx, &context, &*tickets, &*approvals, project_id, actor_id, None)
                .await
                .map(drop)
        }
        .boxed()
    })
}
