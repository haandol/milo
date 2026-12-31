//! The token limits in passes and steps: a request's own, which ends its work like any used-up allowance, and the
//! installation's rolling daily cap, which only holds back what would start.

use control_testkit::{assert_holds, at, number_at, on_paused_clock, text_at};
use domain::{DEFAULT_TOKEN_LIMIT, FACTORY_RETRY_BACKOFF_MS};
use jsjson::{Object, Value, obj};
use platform::{DAILY_TOKEN_WINDOW_MS, Dependencies};
use ports::StepOutcome;
use store::Kind;

use crate::queued_work::QueuedWork;

const DAILY_LIMIT: i64 = 1_000;

/// A ticket's queued work whose request was analysed.
async fn queued() -> Option<QueuedWork> {
    QueuedWork::new("starts once its ticket read back is still in the work states").await
}

/// The same in an installation with a daily cap of [`DAILY_LIMIT`].
async fn queued_below_a_cap() -> Option<QueuedWork> {
    let capped = |all| Dependencies { daily_token_limit: DAILY_LIMIT as f64, ..all };
    QueuedWork::with("starts once its ticket read back is still in the work states", capped).await
}

impl QueuedWork {
    /// Records on the request's analysis, which ended, that its model used these tokens now; None for a use that was not
    /// reported.
    async fn spend(&self, tokens: Option<i64>) {
        let dispatch = &self.dispatch;
        let is_analysis =
            |run: &Object| text_at(run, "kind") == "analysis" && text_at(run, "requestId") == self.request;
        let analysis = text_at(&dispatch.one(Kind::Runs, is_analysis).await, "id");
        let usage =
            tokens.map(|tokens| obj! { "inputTokens" => tokens, "outputTokens" => 0, "totalTokens" => tokens });
        let used = |run: &mut Object| {
            run.set("model", "gpt-test");
            run.set("toolVersion", "codex-test");
            run.set("usage", Value::or_null(usage));
            run.set("updatedAt", dispatch.clock.now());
        };
        dispatch.edit(Kind::Runs, &analysis, used).await;
    }

    /// Lets the pass of an announcement claim the work.
    async fn claim(&self) -> Object {
        self.announce().await;
        let run = self.run().await;
        assert_holds(&run, &[("status", "running".into())]);
        run
    }

    /// Takes a step of the conductor of the claimed run, whose rounds end at once.
    async fn step(&self, claimed: &Object) -> StepOutcome {
        self.dispatch.runner.release();
        self.dispatch.step(&self.run, &text_at(claimed, "conductor.id"), 5_000).await
    }

    fn executions(&self) -> usize {
        self.dispatch.runner.started().len()
    }
}

fn used_up() -> [(&'static str, Value); 2] {
    [("status", "failed".into()), ("stage", "budget_exhausted".into())]
}

#[test]
fn no_work_starts_while_the_installation_is_at_its_daily_cap() {
    on_paused_clock(async || {
        let Some(work) = queued_below_a_cap().await else { return };
        work.spend(Some(DAILY_LIMIT)).await;
        let before = work.run().await;
        work.announce().await;
        assert_eq!(work.dispatch.conductors.started(), []);
        assert_eq!(work.executions(), 0);
        assert_eq!(work.run().await, before);
        // Once that use is older than the window, the next pass starts the work.
        work.dispatch.clock.pass(DAILY_TOKEN_WINDOW_MS + 1).await;
        work.claim().await;
    });
}

#[test]
fn a_pass_lets_running_work_go_on_at_the_daily_cap() {
    on_paused_clock(async || {
        let Some(work) = queued_below_a_cap().await else { return };
        let claimed = work.claim().await;
        work.spend(Some(DAILY_LIMIT)).await;
        work.announce().await;
        let unchanged = [
            ("status", "running".into()),
            ("cancelRequested", false.into()),
            ("conductor.id", at(&claimed, "conductor.id").clone()),
        ];
        assert_holds(&work.run().await, &unchanged);
    });
}

#[test]
fn running_work_starts_no_further_phase_at_the_daily_cap_and_waits_without_a_failure() {
    on_paused_clock(async || {
        let Some(work) = queued_below_a_cap().await else { return };
        let claimed = work.claim().await;
        work.spend(Some(DAILY_LIMIT)).await;
        let outcome = work.step(&claimed).await;
        // It waits for the longest retry wait of the profile, with what it did.
        let parked = work.run().await;
        let due_at = work.dispatch.clock.now() + FACTORY_RETRY_BACKOFF_MS.default;
        let waiting = [
            ("status", "queued".into()),
            ("stage", "retry_waiting".into()),
            ("reason", "budget_exhausted".into()),
            ("retry.failures", 0.into()),
            ("rounds", at(&claimed, "rounds").clone()),
        ];
        assert_holds(&parked, &waiting);
        assert_eq!(number_at(&parked, "retry.dueAt"), due_at);
        assert_eq!(outcome, StepOutcome::Wait { until: due_at });
        assert_eq!(work.executions(), 0);
        // A step that comes once the use is older than the window starts the work again.
        work.dispatch.clock.pass(DAILY_TOKEN_WINDOW_MS + 1).await;
        work.step(&claimed).await;
        assert_eq!(work.executions(), 1);
        assert_ne!(text_at(&work.run().await, "reason"), "budget_exhausted");
    });
}

#[test]
fn work_of_a_request_at_its_own_limit_ends_without_starting_and_starts_one_token_below_it() {
    on_paused_clock(async || {
        let Some(work) = queued().await else { return };
        work.spend(Some(DEFAULT_TOKEN_LIMIT)).await;
        work.announce().await;
        assert_holds(&work.run().await, &used_up());
        assert_eq!(work.executions(), 0);

        let Some(work) = queued().await else { return };
        work.spend(Some(DEFAULT_TOKEN_LIMIT - 1)).await;
        work.claim().await;
    });
}

#[test]
fn a_step_of_claimed_work_whose_request_reached_its_limit_ends_it_without_starting() {
    on_paused_clock(async || {
        let Some(work) = queued().await else { return };
        let claimed = work.claim().await;
        work.spend(Some(DEFAULT_TOKEN_LIMIT)).await;
        work.step(&claimed).await;
        assert_holds(&work.run().await, &used_up());
        assert_eq!(work.executions(), 0);
    });
}

#[test]
fn tokens_whose_use_was_not_reported_never_count_as_none() {
    on_paused_clock(async || {
        let Some(work) = queued().await else { return };
        work.spend(None).await;
        work.announce().await;
        assert_holds(&work.run().await, &used_up());
        assert_eq!(work.executions(), 0);
    });
}
