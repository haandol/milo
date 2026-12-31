//! The features the loop drives, as its tests answer for them.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use automation::Automation;
use base::Result;
use control_loop::{
    LoopAutomation, LoopBaselines, LoopBenchmarks, LoopDefinitions, LoopDelivery, LoopEvolutions, LoopIntake,
    LoopLanding, LoopPatternPeriods, LoopReconciliation, LoopServices, LoopTelemetry, LoopWriteBack,
};
use cstore::{Baseline, Project, Pull, Run, TaskKind, User};
use ctx::Ctx;
use futures::FutureExt;
use jsjson::{Value, obj};
use loop_records::{ReviewWork, Runs};
use platform::Context;
use projects::DecisionApprovals;
use records::Entry;

/// What answers the calls the loop makes on the features.
#[async_trait]
pub trait Answers: Send + Sync {
    /// Answers the call of a feature's method, named as `feature.method`. A record is named by [`reference`], a user of whom
    /// only the id is known by that id, and no time as `Infinity`.
    async fn answer(&self, ctx: &Ctx, call: &str, args: Vec<Value>) -> Result<Value>;

    /// Review automation over the same records, which must answer the read just answered the same; None when it need not.
    fn automation(&self) -> Option<&Automation> {
        None
    }

    /// Told what a read was answered with, and what [`automation`](Answers::automation) answers it.
    fn compare(&self, _call: &str, _answer: &Value, _again: Result<Value>) {}
}

/// Every feature the loop drives, with one's answers.
pub struct Features<A>(pub Arc<A>);

/// The features with these answers, and the rules of the others over the context.
pub fn services_of<A: Answers + 'static>(answers: &Arc<A>, context: &Arc<Context>) -> LoopServices {
    let features = Arc::new(Features(answers.clone()));
    let approvals = Arc::new(DecisionApprovals::new(context.clone()));
    LoopServices {
        runs: features.clone(),
        intake: features.clone(),
        delivery: features.clone(),
        automation: features.clone(),
        landing: features.clone(),
        baselines: features.clone(),
        evolutions: features.clone(),
        benchmarks: features.clone(),
        telemetry: features.clone(),
        factory_definitions: features.clone(),
        ticket_write_back: features.clone(),
        ticket_reconciliation: features.clone(),
        pattern_periods: features,
        ticket_waits: runs::Runs::new(context.clone(), approvals.clone()),
        approvals,
    }
}

/// How a call names a record it was given.
pub fn reference(id: &str, revision: f64) -> Value {
    obj! { "id" => id, "revision" => revision }.into()
}

fn user(user: &User) -> Value {
    reference(&user.id, user.revision)
}

fn pull(pull: &Pull) -> Value {
    reference(&pull.id, pull.revision)
}

fn project(project: &Project) -> Value {
    reference(&project.id, project.revision)
}

fn time(until: Option<i64>) -> Value {
    until.map_or_else(|| "Infinity".into(), Value::from)
}

fn read_pull(answer: &Value) -> Result<Entry<Pull>> {
    Entry::read(answer.to_json().into())
}

impl<A: Answers> Features<A> {
    async fn done(&self, ctx: &Ctx, call: &str, args: Vec<Value>) -> Result<()> {
        self.0.answer(ctx, call, args).await.map(drop)
    }
}

#[async_trait]
impl<A: Answers> Runs for Features<A> {
    async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
        request_id: Option<&str>,
        _: ReviewWork,
    ) -> Result<Entry<Run>> {
        let args = vec![actor_id.into(), project_id.into(), kind.as_str().into(), Value::or_null(request_id)];
        Entry::read(self.0.answer(ctx, "runs.enqueue", args).await?.to_json().into())
    }

    async fn cancel(&self, _: &Ctx, _: &str, _: &str, _: &str, _: f64) -> Result<Entry<Run>> {
        unreachable!("the loop cancels no run itself")
    }
}

#[async_trait]
impl<A: Answers> LoopIntake for Features<A> {
    async fn poll(&self, ctx: &Ctx, connection_id: &str) -> Result<()> {
        self.done(ctx, "intake.pollScheduled", vec![connection_id.into()]).await
    }
}

#[async_trait]
impl<A: Answers> LoopDelivery for Features<A> {
    async fn settle_baseline(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.done(ctx, "delivery.settleBaseline", vec![user(actor), project_id.into(), id.into()]).await
    }

    async fn settle_improvement(&self, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()> {
        self.done(ctx, "delivery.settleImprovement", vec![user(actor), project_id.into(), run_id.into()]).await
    }

    async fn settle_run(self: Arc<Self>, ctx: &Ctx, actor: &User, project_id: &str, run_id: &str) -> Result<()> {
        self.done(ctx, "delivery.settleRun", vec![user(actor), project_id.into(), run_id.into()]).await
    }

    async fn settle_commit(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.done(ctx, "delivery.settleCommit", vec![user(actor), project_id.into(), id.into()]).await
    }

    async fn refresh(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let args = vec![user(actor), project_id.into(), id.into()];
        read_pull(&self.0.answer(ctx, "delivery.refresh", args).await?)
    }

    fn is_publishing(&self, run_id: &str) -> bool {
        let ctx = Ctx::background();
        let answer = self.0.answer(&ctx, "delivery.publishing", vec![run_id.into()]).now_or_never();
        answer.expect("an answer at once").is_ok_and(|answer| answer.truthy())
    }
}

#[async_trait]
impl<A: Answers> LoopAutomation for Features<A> {
    async fn cancel_queued(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.done(ctx, "automation.cancelQueued", vec![user(actor), project_id.into(), id.into()]).await
    }

    async fn stop_queued(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        pull_ids: &HashSet<String>,
    ) -> Result<()> {
        let mut pull_ids: Vec<&str> = pull_ids.iter().map(String::as_str).collect();
        pull_ids.sort_unstable();
        let pull_ids = pull_ids.into_iter().map(Value::from).collect();
        self.done(ctx, "automation.stopQueued", vec![user(actor), project_id.into(), pull_ids]).await
    }

    async fn withdraw_all_disallowed(&self, ctx: &Ctx, actor: &User, project_id: &str) -> Result<()> {
        self.done(ctx, "automation.withdrawAllDisallowed", vec![user(actor), project_id.into()]).await
    }

    async fn reconciler(&self, ctx: &Ctx, of: &Pull) -> Result<Option<User>> {
        let answer = self.0.answer(ctx, "automation.reconciler", vec![pull(of)]).await?;
        if let Some(automation) = self.0.automation() {
            let id = Value::or_null(answer.as_object().map(|user| user.text("id")));
            let again = automation.reconciler(ctx, of).await.map(|user| Value::or_null(user.map(|user| user.id)));
            self.0.compare("reconciler", &id, again);
        }
        (!answer.is_null()).then(|| jsjson::from_value(answer).map_err(Into::into)).transpose()
    }

    async fn is_current(&self, ctx: &Ctx, of: &Entry<Pull>) -> Result<bool> {
        let answer = self.0.answer(ctx, "automation.isCurrent", vec![pull(&of.value)]).await?;
        if let Some(automation) = self.0.automation() {
            let again = LoopAutomation::is_current(automation, ctx, of).await;
            self.0.compare("isCurrent", &answer, again.map(Value::from));
        }
        Ok(answer.truthy())
    }

    async fn classify(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<Entry<Pull>> {
        let args = vec![user(actor), project_id.into(), id.into()];
        read_pull(&self.0.answer(ctx, "automation.classify", args).await?)
    }

    async fn show_administered(&self, ctx: &Ctx, id: &str, is_missing: bool) -> Result<()> {
        self.done(ctx, "automation.showAdministered", vec![id.into(), is_missing.into()]).await
    }

    async fn merge(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.done(ctx, "automation.merge", vec![user(actor), project_id.into(), id.into()]).await
    }

    async fn voided(&self, ctx: &Ctx, of: &Pull, within: &Project) -> Result<bool> {
        let answer = self.0.answer(ctx, "automation.voided", vec![pull(of), project(within)]).await?;
        if let Some(automation) = self.0.automation() {
            let again = LoopAutomation::voided(automation, ctx, of, within).await;
            self.0.compare("voided", &answer, again.map(Value::from));
        }
        Ok(answer.truthy())
    }

    async fn withdraw_voided(&self, ctx: &Ctx, actor: &User, project_id: &str, id: &str) -> Result<()> {
        self.done(ctx, "automation.withdrawVoided", vec![user(actor), project_id.into(), id.into()]).await
    }

    async fn unheld(&self, ctx: &Ctx, of: &Entry<Pull>) -> Result<bool> {
        let answer = self.0.answer(ctx, "automation.unheld", vec![pull(&of.value)]).await?;
        if let Some(automation) = self.0.automation() {
            let again = LoopAutomation::unheld(automation, ctx, of).await;
            self.0.compare("unheld", &answer, again.map(Value::from));
        }
        Ok(answer.truthy())
    }

    async fn unruled(&self, ctx: &Ctx, of: &Entry<Pull>, within: &Project) -> Result<bool> {
        let answer = self.0.answer(ctx, "automation.unruled", vec![pull(&of.value), project(within)]).await?;
        if let Some(automation) = self.0.automation() {
            let again = LoopAutomation::unruled(automation, ctx, of, within).await;
            self.0.compare("unruled", &answer, again.map(Value::from));
        }
        Ok(answer.truthy())
    }
}

#[async_trait]
impl<A: Answers> LoopLanding for Features<A> {
    async fn consider(&self, ctx: &Ctx, admin: &User, within: &Project, of: &Entry<Pull>) -> Result<()> {
        self.done(ctx, "landing.consider", vec![user(admin), project(within), pull(&of.value)]).await
    }
}

#[async_trait]
impl<A: Answers> LoopBaselines for Features<A> {
    async fn renew_relocation(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        ontology_id: &str,
        revision: f64,
    ) -> Result<()> {
        let args =
            vec![actor_id.into(), project_id.into(), ontology_id.into(), revision.into(), "relocation".into()];
        self.done(ctx, "baselines.adoptOntology", args).await
    }

    async fn renew_after_merge(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate_id: &str,
    ) -> Result<Option<Entry<Baseline>>> {
        let args = vec![actor_id.into(), project_id.into(), candidate_id.into()];
        let answer = self.0.answer(ctx, "baselines.renewAfterMerge", args).await?;
        (!answer.is_null()).then(|| Entry::read(answer.to_json().into())).transpose()
    }
}

#[async_trait]
impl<A: Answers> LoopEvolutions for Features<A> {
    async fn request_review(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        revision: f64,
    ) -> Result<()> {
        let args = vec![actor_id.into(), project_id.into(), review_id.into(), revision.into()];
        self.done(ctx, "evolutions.requestReview", args).await
    }
}

#[async_trait]
impl<A: Answers> LoopBenchmarks for Features<A> {
    async fn advance(&self, ctx: &Ctx) -> Result<()> {
        self.done(ctx, "benchmarks.advance", Vec::new()).await
    }
}

#[async_trait]
impl<A: Answers> LoopTelemetry for Features<A> {
    async fn snapshot(&self, ctx: &Ctx) -> Result<()> {
        self.done(ctx, "telemetry.snapshot", Vec::new()).await
    }
}

#[async_trait]
impl<A: Answers> LoopDefinitions for Features<A> {
    async fn observe_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        self.done(ctx, "factoryDefinitions.observeAll", vec![time(until)]).await
    }
}

#[async_trait]
impl<A: Answers> LoopWriteBack for Features<A> {
    async fn reconcile_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        self.done(ctx, "tickets.reconcileAll", vec![time(until)]).await
    }
}

#[async_trait]
impl<A: Answers> LoopReconciliation for Features<A> {
    async fn reconcile_all(&self, ctx: &Ctx) -> Result<()> {
        self.done(ctx, "ticketReconciliation.reconcileAll", Vec::new()).await
    }
}

#[async_trait]
impl<A: Answers> LoopPatternPeriods for Features<A> {
    async fn due(&self, ctx: &Ctx) -> Result<()> {
        self.done(ctx, "patternPeriods.due", Vec::new()).await
    }
}
