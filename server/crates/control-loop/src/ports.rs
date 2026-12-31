//! What the control loop asks of the features it drives.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use automation::Automation;
use base::Result;
use cstore::{Baseline, Project, Pull, User};
use ctx::Ctx;
use delivery::{Delivery, TicketWaits};
use landing::Landing;
use loop_evolutions::{Benchmarks, Evolutions};
use loop_improvements::PatternPeriods;
use loop_records::Runs;
use observability::FactoryTelemetry;
use profile::{Baselines, FactoryDefinitions, OntologyAdoption};
use projects::DecisionApprovals;
use records::Entry;
use tickets::{Intake, TicketReconciliation, TicketWriteBack};

/// The features a control loop drives, and the rules it asks them.
#[derive(Clone)]
pub struct LoopServices {
    pub runs: Arc<dyn Runs>,
    pub intake: Arc<dyn LoopIntake>,
    pub delivery: Arc<dyn LoopDelivery>,
    pub automation: Arc<dyn LoopAutomation>,
    pub landing: Arc<dyn LoopLanding>,
    pub baselines: Arc<dyn LoopBaselines>,
    pub evolutions: Arc<dyn LoopEvolutions>,
    pub benchmarks: Arc<dyn LoopBenchmarks>,
    pub telemetry: Arc<dyn LoopTelemetry>,
    pub factory_definitions: Arc<dyn LoopDefinitions>,
    pub ticket_write_back: Arc<dyn LoopWriteBack>,
    pub ticket_reconciliation: Arc<dyn LoopReconciliation>,
    pub pattern_periods: Arc<dyn LoopPatternPeriods>,
    pub ticket_waits: Arc<dyn TicketWaits>,
    pub approvals: Arc<DecisionApprovals>,
}

/// The periodic poll of a tracker connection.
#[async_trait]
pub trait LoopIntake: Send + Sync {
    /// Polls the connection within the time of one poll. The connection keeps a failure's category, and a poll the time
    /// ends goes on at its cursor.
    async fn poll(&self, ctx: &Ctx, connection_id: &str) -> Result<()>;
}

#[async_trait]
impl LoopIntake for Intake {
    async fn poll(&self, ctx: &Ctx, connection_id: &str) -> Result<()> {
        self.poll_scheduled(ctx, connection_id, None, None).await.map(drop)
    }
}

/// The read-back of publications and commits whose answer was unclear, never sent again from here, and the read of a
/// pull request from its provider.
#[async_trait]
pub trait LoopDelivery: Send + Sync {
    async fn settle_baseline(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()>;
    async fn settle_improvement(&self, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()>;
    async fn settle_run(self: Arc<Self>, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()>;
    async fn settle_commit(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()>;
    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>>;
    /// Whether this process is publishing the run now.
    fn is_publishing(&self, run_id: &str) -> bool;
}

#[async_trait]
impl LoopDelivery for Delivery {
    async fn settle_baseline(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        Delivery::settle_baseline(self, ctx, actor, project_id, id).await.map(drop)
    }

    async fn settle_improvement(&self, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()> {
        Delivery::settle_improvement(self, ctx, actor, project_id, run_id).await.map(drop)
    }

    async fn settle_run(self: Arc<Self>, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()> {
        Delivery::settle_run(&self, ctx, actor, project_id, run_id).await.map(drop)
    }

    async fn settle_commit(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        Delivery::settle_commit(self, ctx, actor, project_id, id).await.map(drop)
    }

    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        Delivery::refresh(self, ctx, actor, project_id, id).await
    }

    fn is_publishing(&self, run_id: &str) -> bool {
        Delivery::is_publishing(self, run_id)
    }
}

/// Tier processing, merges, the provider merge queue and the withdrawal of what a processing mode no longer allows. Each
/// is [`Automation`]'s method of the name.
#[async_trait]
pub trait LoopAutomation: Send + Sync {
    async fn cancel_queued(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()>;
    async fn stop_queued(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_ids: &HashSet<String>,
    ) -> Result<()>;
    async fn withdraw_all_disallowed(&self, ctx: &Ctx, actor: &User, project_id: &str) -> Result<()>;
    async fn reconciler(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<User>>;
    async fn is_current(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool>;
    async fn classify(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>>;
    async fn show_administered(&self, ctx: &Ctx, id: &str, is_missing: bool) -> Result<()>;
    async fn merge(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()>;
    async fn voided(&self, ctx: &Ctx, pull: &Pull, project: &Project) -> Result<bool>;
    async fn withdraw_voided(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()>;
    async fn unheld(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool>;
    async fn unruled(&self, ctx: &Ctx, pull: &Entry<Pull>, project: &Project) -> Result<bool>;
}

#[async_trait]
impl LoopAutomation for Automation {
    async fn cancel_queued(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        Automation::cancel_queued(self, ctx, actor, project_id, id).await
    }

    async fn stop_queued(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_ids: &HashSet<String>,
    ) -> Result<()> {
        Automation::stop_queued(self, ctx, actor, project_id, Some(pull_ids)).await
    }

    async fn withdraw_all_disallowed(&self, ctx: &Ctx, actor: &User, project_id: &str) -> Result<()> {
        Automation::withdraw_all_disallowed(self, ctx, actor, project_id).await
    }

    async fn reconciler(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<User>> {
        Automation::reconciler(self, ctx, pull).await
    }

    async fn is_current(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        Automation::is_current(self, ctx, pull).await
    }

    async fn classify(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        Automation::classify(self, ctx, actor, project_id, id).await
    }

    async fn show_administered(&self, ctx: &Ctx, id: &str, is_missing: bool) -> Result<()> {
        Automation::show_administered(self, ctx, id, is_missing).await
    }

    async fn merge(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        Automation::merge(self, ctx, actor, project_id, id).await.map(drop)
    }

    async fn voided(&self, ctx: &Ctx, pull: &Pull, project: &Project) -> Result<bool> {
        Automation::voided(self, ctx, pull, Some(project)).await
    }

    async fn withdraw_voided(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        Automation::withdraw_voided(self, ctx, actor, project_id, id).await
    }

    async fn unheld(&self, ctx: &Ctx, pull: &Entry<Pull>) -> Result<bool> {
        Automation::unheld(self, ctx, pull, None, None).await
    }

    async fn unruled(&self, ctx: &Ctx, pull: &Entry<Pull>, project: &Project) -> Result<bool> {
        Automation::unruled(self, ctx, pull, Some(project), None).await
    }
}

/// One more step toward merging a pull request in apply mode.
#[async_trait]
pub trait LoopLanding: Send + Sync {
    async fn consider(&self, ctx: &Ctx, admin: &User, project: &Project, pull: &Entry<Pull>) -> Result<()>;
}

#[async_trait]
impl LoopLanding for Landing {
    async fn consider(&self, ctx: &Ctx, admin: &User, project: &Project, pull: &Entry<Pull>) -> Result<()> {
        Landing::consider(self, ctx, admin, project, pull).await
    }
}

/// The renewals of a baseline after merged Milo changes and of a business model whose citations only moved, both under an
/// administrator's authority.
#[async_trait]
pub trait LoopBaselines: Send + Sync {
    async fn renew_relocation(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        ontology_id: &str,
        revision: f64,
    ) -> Result<()>;
    /// Answers the renewed baseline, None when the candidate waits for an administrator's adoption.
    async fn renew_after_merge(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate_id: &str,
    ) -> Result<Option<Entry<Baseline>>>;
}

#[async_trait]
impl LoopBaselines for Baselines {
    async fn renew_relocation(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        ontology_id: &str,
        revision: f64,
    ) -> Result<()> {
        let adoption = OntologyAdoption::Relocation;
        self.adopt_ontology(ctx, actor_id, project_id, ontology_id, revision, adoption).await.map(drop)
    }

    async fn renew_after_merge(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate_id: &str,
    ) -> Result<Option<Entry<Baseline>>> {
        Baselines::renew_after_merge(self, ctx, actor_id, project_id, candidate_id).await
    }
}

/// The review a signal on a request iteration starts.
#[async_trait]
pub trait LoopEvolutions: Send + Sync {
    async fn request_review(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        revision: f64,
    ) -> Result<()>;
}

#[async_trait]
impl LoopEvolutions for Evolutions {
    async fn request_review(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        revision: f64,
    ) -> Result<()> {
        Evolutions::request_review(self, ctx, actor_id, project_id, review_id, revision).await.map(drop)
    }
}

/// The next replay of every running benchmark comparison.
#[async_trait]
pub trait LoopBenchmarks: Send + Sync {
    async fn advance(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl LoopBenchmarks for Benchmarks {
    async fn advance(&self, ctx: &Ctx) -> Result<()> {
        Benchmarks::advance(self, ctx, None).await
    }
}

/// The gauges of the factory.
#[async_trait]
pub trait LoopTelemetry: Send + Sync {
    async fn snapshot(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl LoopTelemetry for FactoryTelemetry {
    async fn snapshot(&self, ctx: &Ctx) -> Result<()> {
        FactoryTelemetry::snapshot(self, ctx).await
    }
}

/// The read of every project's factory definition from its repository.
#[async_trait]
pub trait LoopDefinitions: Send + Sync {
    /// Starts no project's read once the time is `until`, in milliseconds; None for no bound.
    async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()>;
}

#[async_trait]
impl LoopDefinitions for FactoryDefinitions {
    async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        FactoryDefinitions::observe_all(self, ctx, until).await
    }
}

/// The write-back of what happened to the work of every ticket.
#[async_trait]
pub trait LoopWriteBack: Send + Sync {
    /// Starts no ticket's write once the time is `until`, in milliseconds; None for no bound.
    async fn reconcile_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()>;
}

#[async_trait]
impl LoopWriteBack for TicketWriteBack {
    async fn reconcile_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        TicketWriteBack::reconcile_all(self, ctx, until).await
    }
}

/// The re-read of the tickets of waiting and running work.
#[async_trait]
pub trait LoopReconciliation: Send + Sync {
    async fn reconcile_all(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl LoopReconciliation for TicketReconciliation {
    async fn reconcile_all(&self, ctx: &Ctx) -> Result<()> {
        TicketReconciliation::reconcile_all(self, ctx).await
    }
}

/// The pattern reviews whose slot came.
#[async_trait]
pub trait LoopPatternPeriods: Send + Sync {
    async fn due(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl LoopPatternPeriods for PatternPeriods {
    async fn due(&self, ctx: &Ctx) -> Result<()> {
        PatternPeriods::due(self, ctx).await
    }
}
