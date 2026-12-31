//! Two steps at once, late results, stops and restarts: what the runs keep to when their processes race.

use cstore::{RunStatus, TaskKind};
use domain::{SNAPSHOT_TOO_LARGE_REASON, SNAPSHOT_TOO_LARGE_STAGE, SnapshotTooLarge};
use futures::FutureExt;
use futures::future::try_join;
use ports::StepOutcome;
use runs::ExecutionStep;
use store::Kind;
use tokio::join;
use work_domain::runs::ReviewWork;

use crate::recording::RECORDING;
use crate::work::{BASELINE, Work, conducted_by, settled};

/// A superseded conductor's step neither accepts its round nor records another outcome over the run; the new conductor
/// follows the same execution and accepts its result.
#[tokio::test(flavor = "multi_thread")]
async fn a_superseded_conductor_leaves_its_result_to_the_new_one() {
    let Some(work) = Work::start(&BASELINE, conducted_by("old")).await else { return };
    let replaced = async {
        work.runner.called(1).await;
        let replaced = work.edit(conducted_by("replacement")).await;
        work.runner.open();
        replaced
    };
    let (_, replaced) = join!(work.runs.advance(&work.world.ctx, &work.run_id, "old", 60_000), replaced);
    let run = work.run().await;
    assert_eq!((run.revision, run.status), (replaced.revision, RunStatus::Running));
    assert_eq!(work.accepted().await, 0);

    assert_eq!(work.advance("old", 50).await, StepOutcome::End);
    assert_eq!(work.advance("replacement", 5_000).await, StepOutcome::End);
    assert_eq!(work.run().await.status, RunStatus::Completed);
    assert_eq!((work.accepted().await, work.runner.started(), work.runner.attached()), (1, 1, 1));
}

/// A state machine may run a step again while its first invocation still runs elsewhere: both answer, and neither fails the
/// work.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_that_runs_twice_at_once_starts_and_accepts_its_round_once() {
    let Some(work) = Work::start(&BASELINE, conducted_by("conductor")).await else { return };
    assert_eq!(work.advance("conductor", 50).await, StepOutcome::Continue);
    let retried = async {
        work.runner.called(2).await;
        let other = work.another_service();
        let opened = async {
            work.runner.called(3).await;
            work.runner.open();
        };
        join!(other.advance(&work.world.ctx, &work.run_id, "conductor", 60_000), opened).0
    };
    let (first, retried) = join!(work.runs.advance(&work.world.ctx, &work.run_id, "conductor", 60_000), retried);
    assert_eq!((first.unwrap(), retried.unwrap()), (StepOutcome::Continue, StepOutcome::End));
    assert_eq!(work.run().await.status, RunStatus::Completed);
    assert_eq!((work.accepted().await, work.runner.started()), (1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_running_work_ends_it_and_refuses_its_late_result() {
    let Some(work) = Work::start(&BASELINE, |_| ()).await else { return };
    let ctx = &work.world.ctx;
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runner.called(1).await;
    let run = work.run().await;
    work.runs.cancel(ctx, &run.actor_id, &run.project_id, &run.id, run.revision).await.expect("the cancelled run");
    work.runs.idle(ctx).await.unwrap();
    work.runner.open();
    let run = work.run().await;
    assert_eq!((run.status, &*run.stage, run.active_since), (RunStatus::Cancelled, "cancelled", None));
    assert_eq!(work.accepted().await, 0);
}

/// Reading the same commit again answers the same, so the work neither starts nor waits for a retry.
#[tokio::test(flavor = "multi_thread")]
async fn work_whose_snapshot_is_past_its_limit_fails_at_once_with_why() {
    let Some(work) = Work::start(&BASELINE, |_| ()).await else { return };
    work.source.refuse("snapshot", SnapshotTooLarge);
    work.runs.spawn(&work.run_id, ExecutionStep::default());
    work.runs.idle(&work.world.ctx).await.unwrap();
    let run = work.run().await;
    assert_eq!((run.status, &*run.stage), (RunStatus::Failed, SNAPSHOT_TOO_LARGE_STAGE));
    assert_eq!((run.reason.as_deref(), run.active_since), (Some(SNAPSHOT_TOO_LARGE_REASON), None));
    assert!(run.retry.get().is_none());
    assert_eq!((work.runner.started(), work.accepted().await), (0, 0));
}

/// The step does not wait for the execution again: it records the end as unconfirmed, a stage that keeps the work's place,
/// and the execution's late result changes nothing. A step's process may be frozen as soon as it answers, so the execution
/// is cancelled by then, even when a process that never read the work's source still waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_noticed_after_its_grace_ends_the_work_unconfirmed() {
    let Some(work) = Work::start(&BASELINE, conducted_by("conductor")).await else { return };
    assert_eq!(work.advance("conductor", 50).await, StepOutcome::Continue);
    let asked_at = work.world.context.now() as f64 - 50_000.0;
    work.edit(|run| {
        run.set("cancelRequested", true);
        run.set("cancelRequestedAt", asked_at);
        run.set("stage", "stopping");
    })
    .await;
    let runner = work.runner.clone();
    work.source.during("snapshot", move || async move { runner.called(2).await }.boxed());
    let late = work.another_service();
    late.advance(&work.world.ctx, &work.run_id, "conductor", 5_000).await.expect("the late step");
    assert_eq!(work.runner.cancelled(), ["work-1"]);
    assert_eq!(work.publisher.traced(), ["work-1"]);
    let ended = work.run().await;
    assert_eq!((ended.status, &*ended.stage), (RunStatus::Unknown, "termination_unknown"));

    work.runner.open();
    settled(&late).await;
    assert_eq!(work.run().await.revision, ended.revision);
    assert_eq!(work.accepted().await, 0);
}

/// The execution runs on in the runtime when its process stops. The round is neither ended nor counted again, and another
/// recovery changes nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_follows_a_live_round_and_accepts_it_once() {
    let Some(work) = Work::start(&BASELINE, conducted_by("conductor")).await else { return };
    let ctx = &work.world.ctx;
    assert_eq!(work.advance("conductor", 50).await, StepOutcome::Continue);
    let restarted = work.another_service();
    restarted.recover(ctx).await.unwrap();
    let followed = work.run().await;
    assert_eq!((followed.status, work.runner.followed().len()), (RunStatus::Running, 1));

    work.runner.open();
    restarted.idle(ctx).await.unwrap();
    let completed = work.run().await;
    assert_eq!((completed.status, completed.rounds), (RunStatus::Completed, followed.rounds));
    assert_eq!((work.accepted().await, work.runner.started(), work.runner.attached()), (1, 1, 1));

    work.another_service().recover(ctx).await.unwrap();
    assert_eq!(work.run().await.revision, completed.revision);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_leaves_a_round_whose_execution_is_gone_to_its_owner() {
    let Some(work) = Work::start(&BASELINE, |_| ()).await else { return };
    let before = work.run().await;
    work.runs.recover(&work.world.ctx).await.unwrap();
    let run = work.run().await;
    assert_eq!((run.status, &*run.stage), (RunStatus::AwaitingUser, "interrupted"));
    assert_eq!((run.active_since, run.rounds), (None, before.rounds));
    assert_eq!(work.runner.started(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_admissions_of_the_same_work_at_once_admit_one_run() {
    let runs_of = |state| RECORDING.fixture.records(state).of(Kind::Runs).count();
    let call = RECORDING.first(|call| {
        let case = &call.case;
        case.call == "enqueue"
            && case.failure.is_none()
            && call.args.kind == "analysis"
            && runs_of(case.after) == runs_of(case.before) + 1
    });
    let Some(work) = Work::start(&call, |_| ()).await else { return };
    let (args, ctx, other) = (&call.args, &work.world.ctx, work.another_service());
    let (actor, project, request) = (args.actor.text("id"), &args.project_id, args.request_id.as_deref());
    let review = ReviewWork::default;
    let (one, two) = try_join(
        work.runs.enqueue(ctx, &actor, project, TaskKind::Analysis, request, review()),
        other.enqueue(ctx, &actor, project, TaskKind::Analysis, request, review()),
    )
    .await
    .expect("both admissions are answered");
    assert_eq!(one.value.id, two.value.id);
    let stored = work.world.records(&[Kind::Runs]).await;
    assert_eq!(stored.of(Kind::Runs).count(), runs_of(call.case.before) + 1);
}
