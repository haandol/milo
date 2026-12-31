//! A pull request's review whose run has to stop after a step of its conductor started the review's execution and left it
//! running. Nothing else ends that execution before its own limit, and it uses tokens until then.

use std::sync::Arc;

use control::TERMINATION_GRACE_MS;
use control_testkit::{Assessment, Cancellation, RecordingTelemetry, assert_holds, on_paused_clock, text_at};
use cruntime::{ModelCall, RuntimeReviewResult};
use domain::{Code, fail};
use jsjson::Object;
use observability_domain::ModelCallRound;
use ports::{StepOutcome, WorkDetached};
use rules::telemetry::run_trace_id;
use store::Kind;

use crate::scenario::Scenario;

/// The recorded test of a pull request that waits for its first review.
const TEST: &str = "a Milo pull request a person closed on the provider and reopened > reads it on GitHub at every tick of \
                    its project, writing nothing while it stays closed";

/// The one execution of these tests.
const EXECUTION: &str = "00000000-0000-4000-8000-000000000001";

/// Starts the execution, or follows it, until the step or the review ends.
async fn run_on(Assessment { ctx, lifecycle, .. }: Assessment) -> base::Result<RuntimeReviewResult> {
    if lifecycle.attach.is_none() {
        let callbacks = lifecycle.callbacks.expect("the callbacks of a run's step");
        callbacks.waiting(&ctx).await?;
        callbacks.started(&ctx, EXECUTION).await?;
    }
    let detach = lifecycle.detach.expect("the end of a conductor's step");
    tokio::select! {
        biased;
        _ = ctx.done() => fail(Code::Cancelled),
        _ = detach.done() => Err(WorkDetached.into()),
    }
}

/// A review whose execution its conductor's first step left running, and whose cancellation was asked for since.
struct StoppedReview {
    scenario: Scenario,
    run: String,
    conductor: String,
}

impl StoppedReview {
    async fn start() -> Option<StoppedReview> {
        let scenario = Scenario::at(TEST).await?;
        scenario.runner.assessed.wait(run_on);
        // One pass queues the review, and the next gives it a conductor.
        scenario.passes(2).await;
        let review = scenario.one(Kind::Runs, |run| run.text("kind") == "pull_review").await;
        let review =
            StoppedReview { run: review.text("id"), conductor: text_at(&review, "conductor.id"), scenario };
        assert_eq!(review.step().await, StepOutcome::Continue);
        let running = review.scenario.run(&review.run).await;
        assert_eq!(running.work_id.get().map(String::as_str), Some(EXECUTION));
        let runs = &review.scenario.services.runs;
        let cancelled =
            runs.cancel(&review.scenario.ctx, "admin", &running.project_id, &running.id, running.revision).await;
        cancelled.expect("a cancellation");
        assert!(review.scenario.runner.cancelled().is_empty());
        Some(review)
    }

    /// Takes a step of the conductor, whose context ends with its answer, as a Lambda's does.
    async fn step(&self) -> StepOutcome {
        let Scenario { world, .. } = &self.scenario;
        let (ctx, _ended) = world.ctx.with_cancel();
        let step = world.services.runs.advance(&ctx, &self.run, &self.conductor, 1_000);
        Box::pin(step).await.expect("a step that ends")
    }

    /// Takes the conductor's next step, and fails unless the execution was cancelled when it answers. Answers the run.
    async fn stopped(&self) -> Object {
        assert_eq!(self.step().await, StepOutcome::End);
        assert_eq!(self.scenario.runner.cancelled(), [EXECUTION]);
        self.scenario.record(Kind::Runs, &self.run).await
    }
}

const UNCONFIRMED: [(&str, &str); 2] = [("status", "unknown"), ("stage", "termination_unknown")];

#[test]
fn a_step_in_the_grace_of_a_stopped_review_cancels_its_execution() {
    on_paused_clock(async || {
        let Some(review) = StoppedReview::start().await else { return };
        let ended = review.stopped().await;
        assert_holds(&ended, &[("status", "cancelled".into()), ("stage", "cancelled".into())]);
    });
}

#[test]
fn a_stopped_review_whose_execution_does_not_confirm_its_end_is_unconfirmed() {
    on_paused_clock(async || {
        let Some(review) = StoppedReview::start().await else { return };
        review.scenario.runner.ignore_cancellations();
        assert_holds(&review.stopped().await, &UNCONFIRMED.map(|(key, value)| (key, value.into())));
    });
}

#[test]
fn a_cancellation_that_outlasts_the_grace_of_a_stopped_review_is_asked_for_once() {
    on_paused_clock(async || {
        let Some(review) = StoppedReview::start().await else { return };
        let Scenario { world, .. } = &review.scenario;
        let clock = world.clock.clone();
        world.runner.cancelling.wait(move |_| {
            let clock = clock.clone();
            async move {
                clock.pass(2 * TERMINATION_GRACE_MS).await;
                Ok(())
            }
        });
        // The step's rounds ask for the cancellation within the grace, and the step gives them up while it goes on.
        assert_holds(&review.stopped().await, &UNCONFIRMED.map(|(key, value)| (key, value.into())));
        world.clock.pass(2 * TERMINATION_GRACE_MS).await;
        assert_eq!(world.runner.cancelled(), [EXECUTION]);
    });
}

#[test]
fn a_step_after_the_grace_of_a_stopped_review_cancels_its_execution_all_the_same() {
    on_paused_clock(async || {
        let Some(review) = StoppedReview::start().await else { return };
        let Scenario { world, .. } = &review.scenario;
        // The execution ends by its cancellation alone, and nothing confirms that end. A confirmed one may be recorded as
        // cancelled too: its rounds can hear of the stop and have it confirmed before the step judges that the grace is over.
        world.runner.ignore_cancellations();
        let runner = world.runner.clone();
        world.runner.assessed.wait(move |_| {
            let runner = runner.clone();
            async move {
                runner.cancellation().await;
                fail(Code::Cancelled)
            }
        });
        let clock = &world.clock;
        clock.pass(TERMINATION_GRACE_MS + 1_000).await;
        let late = clock.now();
        assert_holds(&review.stopped().await, &UNCONFIRMED.map(|(key, value)| (key, value.into())));
        // Once the work is stopped the step waits for nothing.
        assert_eq!(clock.now(), late);
    });
}

#[test]
fn the_model_calls_of_a_cancellation_that_outlasts_its_step_are_traced() {
    on_paused_clock(async || {
        let Some(mut review) = StoppedReview::start().await else { return };
        let telemetry = Arc::new(RecordingTelemetry::new());
        review.scenario = review.scenario.deployed_with(|all| all.telemetry = telemetry.clone());
        // Longer than a step waits for a cancellation, by far.
        const CANCELLING_MS: i64 = 60_000;
        let world = &review.scenario.world;
        let clock = world.clock.clone();
        world.runner.cancelling.wait(move |Cancellation { work_id, collected }| {
            let clock = clock.clone();
            async move {
                clock.pass(CANCELLING_MS).await;
                let calls = vec![ModelCall { model: "fixture-only".to_owned(), ..ModelCall::default() }];
                collected(ModelCallRound { work_id, calls, ..ModelCallRound::default() }, None);
                Ok(())
            }
        });
        let traced = || {
            let spans = telemetry.batches().into_iter().flat_map(|batch| batch.agent_spans);
            spans.filter(|span| span.trace_id == run_trace_id(&review.run)).count()
        };
        world.clock.pass(TERMINATION_GRACE_MS + 1_000).await;
        let late = world.clock.now();
        assert_holds(&review.stopped().await, &UNCONFIRMED.map(|(key, value)| (key, value.into())));
        assert!(world.clock.now() < late + CANCELLING_MS);
        assert_eq!(traced(), 0);
        world.clock.until(late + CANCELLING_MS + 1_000).await;
        // The round and its one model call.
        assert_eq!(traced(), 2);
    });
}
