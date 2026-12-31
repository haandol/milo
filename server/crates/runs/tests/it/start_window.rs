//! The time between recording an execution and sending it, in which the run may end elsewhere.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeCheckResult, RuntimeReviewResult};
use cstore::RunStatus;
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::{Object, Value};
use ports::{
    CollectedRounds, InfrastructureFailure, Lifecycle, Observation, Recovery, Runner, StartRefused, ToolReadiness,
    Unsupported, WorkResult,
};
use store::{Store, atomic};
use storetest::Table;
use tokio::join;
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::work::{BASELINE, Work, conducted_by};

/// Records the execution it is asked to start, then waits before it would mark it sent and send it. In the transaction that
/// would mark it, it asks whether the run still waits for it, and sends nothing when it does not. Read again, the execution
/// that was never sent has ended.
#[derive(Default)]
struct WaitingRunner {
    store: OnceLock<Arc<Store>>,
    recorded: Notify,
    may_send: Notify,
    sent: AtomicUsize,
}

#[async_trait]
impl Runner for WaitingRunner {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        Ok(ToolReadiness::default())
    }

    async fn perform(&self, ctx: &Ctx, _: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        if lifecycle.attach.is_some() {
            Err(InfrastructureFailure::new(Code::NotReady))?;
        }
        let step = lifecycle.callbacks.as_ref().expect("the step's callbacks");
        step.started(ctx, "work-1").await?;
        self.recorded.notify_one();
        self.may_send.notified().await;
        let (store, own) = (self.store.get().expect("the store"), ctx.without_cancel());
        let marking = atomic(&**store, &own, |ctx| async move { step.sending(&ctx, "work-1").await });
        marking.await.map_err(|_| StartRefused)?;
        self.sent.fetch_add(1, Ordering::SeqCst);
        ctx.done().await;
        fail(Code::Cancelled)
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        Err(Unsupported)?
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        Err(Unsupported)?
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        Ok(Recovery { terminated: true, ..Recovery::default() })
    }

    async fn observe(&self, _: &Ctx, _: &str, _: CollectedRounds) -> Result<Observation> {
        Ok(Observation::Ended)
    }
}

/// Before the recorded execution is sent, the run's cancellation is recorded, and the dispatcher records its end as
/// unconfirmed and confirms it by reading the executions again. The step that still holds the run then sends nothing, and its
/// late outcome does not turn the cancelled run back to unknown.
#[tokio::test(flavor = "multi_thread")]
async fn an_execution_is_never_sent_for_work_whose_end_was_confirmed_meanwhile() {
    let Some(table) = Table::create().await.map(Arc::new) else { return };
    let runner = Arc::new(WaitingRunner::default());
    let work = Work::executed_by(runner, table, &BASELINE, conducted_by("conductor")).await;
    let (world, runner) = (&work.world, &work.runner);
    assert!(runner.store.set(world.store.clone()).is_ok());
    let confirmed = async {
        timeout(Duration::from_secs(30), runner.recorded.notified()).await.expect("the recorded execution");
        // The cancellation is recorded after its grace passed, since its notice was lost.
        let asked_at = world.context.now() - 50_000;
        work.edit(|run| {
            run.set("cancelRequested", true);
            run.set("cancelRequestedAt", asked_at);
            run.set("stage", "stopping");
        })
        .await;
        let dispatcher = work.another_service();
        dispatcher.unconfirmed_end(&world.ctx, &work.run_id).await;
        dispatcher.confirm_ends(&world.ctx).await.unwrap();
        let confirmed = work.run().await;
        runner.may_send.notify_one();
        confirmed
    };
    let (_, confirmed) = join!(work.runs.advance(&world.ctx, &work.run_id, "conductor", 60_000), confirmed);
    assert_eq!(confirmed.status, RunStatus::Cancelled);
    work.runs.idle(&world.ctx).await.unwrap();
    let run = work.run().await;
    assert_eq!((run.status, run.stage), (RunStatus::Cancelled, confirmed.stage));
    assert_eq!(runner.sent.load(Ordering::SeqCst), 0);
}

/// The dispatcher confirmed the end of the cancelled run; then the step's grace ends with the end unconfirmed.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_unconfirmed_outcome_never_rewrites_an_ended_run() {
    let Some(work) = Work::start(&BASELINE, conducted_by("conductor")).await else { return };
    let ended = work
        .edit(|run| {
            run.set("status", "cancelled");
            run.set("stage", "cancelled");
            run.set("cancelRequested", true);
            run.set("activeSince", Value::Null);
        })
        .await;
    work.runs.record_failed_end(&work.world.ctx, &work.run_id, &Code::OutcomeUnknown.error()).await.unwrap();
    let run = work.run().await;
    assert_eq!((run.status, run.revision), (RunStatus::Cancelled, ended.revision));
}
