//! What the steps of a conductor continue: the run, its execution and the source both read.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use base::Result;
use control::{HANDOVER_STEPS, StepAnswer, StepLimits, StepRuns, conductor_step};
use control_testkit::{Dispatch, assert_holds, at, on_paused_clock, text_at};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::Value;
use ports::{ConductorPort, StepOutcome};

use crate::change::{Change, step_event};

#[test]
fn a_step_answers_the_same_run_and_conductor_the_steps_taken_and_where_to_go_next() {
    on_paused_clock(async || {
        let Some(change) = Change::queued("a conductor step > answers the state machine").await else { return };
        change.runner.hold();
        let conductor = change.claimed().await;
        let next = |steps_taken, outcome| StepAnswer {
            run_id: change.run.clone(),
            conductor: conductor.clone(),
            steps_taken,
            outcome,
        };
        let answer = change.held_step(&change, &step_event(&change.run, &conductor, 0)).await;
        assert_eq!(answer, next(1, StepOutcome::Continue));
        change.runner.release();
        let answer = change.step(&step_event(&change.run, &conductor, 1)).await;
        assert_eq!(answer.unwrap(), next(2, StepOutcome::End));
        // The input names a run and a conductor and nothing else.
        let with_actor = step_event(&change.run, &conductor, 0).with("actorId", "admin");
        change.step(&with_actor).await.expect_err("a step of an event with an actor");
    });
}

#[test]
fn a_long_running_run_is_handed_to_a_new_conductor_that_continues_the_same_work() {
    on_paused_clock(async || {
        let Some(change) = Change::queued("a conductor step > hands a long-running run").await else { return };
        change.runner.hold();
        let first = change.claimed().await;
        let answer = change.held_step(&change, &step_event(&change.run, &first, HANDOVER_STEPS - 1)).await;
        assert_eq!(answer.outcome, StepOutcome::End);
        let next = change.conductor().await;
        assert!(next != first && !next.is_empty(), "the run names {next:?} after {first:?}");
        assert_eq!(change.conductors_started(), [first, next.clone()]);
        change.runner.release();
        let answer = change.step(&step_event(&change.run, &next, 0)).await;
        assert_eq!(answer.unwrap().outcome, StepOutcome::End);
        let run = change.record().await;
        let attempts = at(&run, "attempts").as_array().unwrap_or_default().iter().filter_map(Value::as_object);
        let attempts: Vec<String> = attempts.map(|attempt| attempt.text("workId")).collect();
        assert_eq!(attempts, change.runner.builds());
        assert_eq!(attempts.len(), 1);
    });
}

/// Runs whose first step is followed by a person's cancellation of its run, which came after the step's last look at it.
struct CancelledAfterwards {
    dispatch: Arc<Dispatch>,
    is_cancelled: AtomicBool,
}

#[async_trait]
impl StepRuns for CancelledAfterwards {
    async fn advance(&self, ctx: &Ctx, run_id: &str, conductor: &str, slice_ms: i64) -> Result<StepOutcome> {
        let outcome = self.dispatch.services.runs.advance(ctx, run_id, conductor, slice_ms).await;
        if !self.is_cancelled.swap(true, Ordering::Relaxed) {
            self.dispatch.cancel(run_id).await;
        }
        outcome
    }

    async fn handover(
        &self,
        ctx: &Ctx,
        run_id: &str,
        conductor: &str,
        conductors: &dyn ConductorPort,
    ) -> Result<bool> {
        self.dispatch.services.runs.handover(ctx, run_id, conductor, conductors).await
    }
}

#[test]
fn a_run_cancelled_as_its_conductors_last_step_ended_is_stopped_by_that_conductors_next_step() {
    on_paused_clock(async || {
        let test = "a conductor step > keeps a long-running run whose cancellation";
        let Some(change) = Change::queued(test).await else { return };
        change.runner.hold();
        let first = change.claimed().await;
        let runs = CancelledAfterwards { dispatch: change.dispatch.clone(), is_cancelled: AtomicBool::new(false) };
        let event = step_event(&change.run, &first, HANDOVER_STEPS - 1).to_json();
        let telemetry = &*change.services.factory_telemetry;
        change.runner.glance(true);
        let limits = StepLimits::default();
        let answer =
            conductor_step(&change.ctx, &runs, telemetry, &*change.conductors, event.as_bytes(), limits).await;
        change.runner.glance(false);
        // A new conductor's first step would come later.
        assert_eq!(answer.unwrap().outcome, StepOutcome::Continue);
        assert_eq!(change.conductor().await, first);
        let answer = change.step(&step_event(&change.run, &first, HANDOVER_STEPS)).await;
        assert_eq!(answer.unwrap().outcome, StepOutcome::End);
        let ended = [("status", "cancelled".into()), ("conductor", Value::Null)];
        assert_holds(&change.record().await, &ended);
        assert_eq!(change.conductors_started(), [first]);
        assert_eq!((change.runner.builds().len(), change.asked("publish")), (1, 0));
    });
}

#[test]
fn the_steps_that_follow_a_round_read_its_source_once_in_each_process() {
    on_paused_clock(async || {
        let Some(change) = Change::queued("a conductor step > answers the state machine").await else { return };
        change.runner.hold();
        let conductor = change.claimed().await;
        let step = |steps_taken| step_event(&change.run, &conductor, steps_taken);
        assert_eq!(change.held_step(&change, &step(0)).await.outcome, StepOutcome::Continue);
        let read = change.asked("snapshot");
        assert!(read > 0, "the round started without its source");
        for steps_taken in 1..=2 {
            assert_eq!(change.held_step(&change, &step(steps_taken)).await.outcome, StepOutcome::Continue);
        }
        assert_eq!(change.asked("snapshot"), read);
        change.runner.release();
        assert_eq!(change.step(&step(3)).await.unwrap().outcome, StepOutcome::End);
        assert_eq!(change.runner.builds().len(), 1);
    });
}

#[test]
fn a_following_step_whose_read_of_the_source_goes_unanswered_leaves_the_round_to_the_next_step() {
    on_paused_clock(async || {
        let Some(change) = Change::queued("a conductor step > answers the state machine").await else { return };
        change.runner.hold();
        let conductor = change.claimed().await;
        let step = |steps_taken| step_event(&change.run, &conductor, steps_taken);
        assert_eq!(change.held_step(&change, &step(0)).await.outcome, StepOutcome::Continue);

        // Another process has not read the source.
        let other = change.another();
        let read = change.asked("snapshot");
        change.provider.reading.set(|_| fail(Code::ProviderUnavailable));
        assert_eq!(change.held_step(&other, &step(1)).await.outcome, StepOutcome::Continue);
        assert!(change.asked("snapshot") > read, "the step read no source");
        assert_eq!(text_at(&change.record().await, "status"), "running");
        change.provider.reading.clear();
        change.runner.release();
        assert_eq!(change.step_in(&other, &step(2)).await.unwrap().outcome, StepOutcome::End);
        let status = text_at(&change.record().await, "status");
        assert!(!matches!(&*status, "running" | "failed"), "the run is {status}");
        assert_eq!(change.runner.builds().len(), 1);
    });
}
