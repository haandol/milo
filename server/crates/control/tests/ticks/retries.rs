//! Retries that a run's own conductor claims, and the work of a subtask: each starts only on a new read of the ticket,
//! which is the parent's for a subtask.

use std::sync::Arc;

use base::Error;
use control::PassOptions;
use control_testkit::{Dispatch, assert_holds, at, number_at, on_paused_clock, text_at, ticket};
use domain::{Code, fail};
use jsjson::{Object, Value};
use ports::{InfrastructureFailure, STEP_SLICE_MS, StepOutcome};
use store::Kind;

use crate::{is_code_work, tickets_read};

/// Code work whose first round failed on the infrastructure, at the instant its retry is due: the conductor's step comes
/// then, before a tick of the project reads the ticket. The work it starts from then on goes on until the test lets it.
struct Retry {
    dispatch: Arc<Dispatch>,
    run: String,
    conductor: String,
    /// The run as its first round left it.
    waiting: Object,
    earlier_builds: usize,
    earlier_reads: usize,
}

impl Retry {
    async fn new(test: &str) -> Option<Retry> {
        let dispatch = Dispatch::at(test, "runs.advance", |all| all).await?;
        dispatch.tracker.set_ticket("701", ticket("In Progress", 1));
        let run = text_at(&dispatch.one(Kind::Runs, is_code_work).await, "id");
        Some(Retry::of(dispatch, run).await)
    }

    async fn of(dispatch: Arc<Dispatch>, run: String) -> Retry {
        let conductor = text_at(&dispatch.record(Kind::Runs, &run).await, "conductor.id");
        // The dispatch that claimed the work came before the recorded test's first call.
        dispatch.conductors.keep(&run, &conductor);
        dispatch.provider.fail_work(Some(Error::new(InfrastructureFailure::new(Code::NotReady))));
        let outcome = dispatch.step(&run, &conductor, 5_000).await;
        dispatch.provider.fail_work(None);
        let waiting = dispatch.record(Kind::Runs, &run).await;
        assert_holds(&waiting, &waits_for_a_retry(&conductor));
        let due_at = number_at(&waiting, "retry.dueAt");
        assert_eq!(outcome, StepOutcome::Wait { until: due_at });
        dispatch.runner.hold();
        dispatch.clock.until(due_at).await;
        let (earlier_builds, earlier_reads) = (dispatch.runner.builds().len(), dispatch.tracker.reads().len());
        Retry { dispatch, run, conductor, waiting, earlier_builds, earlier_reads }
    }

    async fn step(&self) -> StepOutcome {
        self.dispatch.step(&self.run, &self.conductor, 5_000).await
    }

    async fn run(&self) -> Object {
        self.dispatch.record(Kind::Runs, &self.run).await
    }

    async fn request(&self) -> Object {
        self.dispatch.record(Kind::Requests, &text_at(&self.waiting, "requestId")).await
    }

    /// Takes the step of the conductor that starts the retry and leaves it running.
    async fn start(&self) {
        self.dispatch.runner.glance(true);
        let outcome = self.dispatch.step(&self.run, &self.conductor, STEP_SLICE_MS).await;
        assert_eq!(outcome, StepOutcome::Continue);
        self.assert_rounds(1);
        assert_holds(&self.run().await, &[("status", "running".into())]);
    }

    /// Fails unless as many rounds started since the first one failed.
    #[track_caller]
    fn assert_rounds(&self, count: usize) {
        assert_eq!(self.dispatch.runner.builds().len() - self.earlier_builds, count);
    }

    /// Fails unless ticket 701 was read this often since then, alone.
    #[track_caller]
    fn assert_reads(&self, count: usize) {
        let reads = self.dispatch.tracker.reads();
        assert_eq!(tickets_read(&reads[self.earlier_reads..]), vec![["701"]; count]);
    }
}

fn waits_for_a_retry(conductor: &str) -> [(&'static str, Value); 3] {
    [("status", "queued".into()), ("stage", "retry_waiting".into()), ("conductor.id", conductor.into())]
}

#[test]
fn a_retry_starts_no_round_once_its_ticket_moved_which_one_read_finds() {
    on_paused_clock(async || {
        for state in ["Done", "Backlog"] {
            let test =
                format!("reads the ticket before the retry starts and starts no round when it moved to {state}");
            let Some(retry) = Retry::new(&test).await else { return };
            retry.dispatch.tracker.set_ticket("701", ticket(state, 1));
            assert_eq!(retry.step().await, StepOutcome::End);
            retry.assert_reads(1);
            retry.assert_rounds(0);
            let (run, request) = (retry.run().await, retry.request().await);
            if state == "Done" {
                assert_holds(&run, &[("status", "cancelled".into())]);
                assert_holds(&request, &[("state", "cancelled".into())]);
            } else {
                assert_holds(&run, &[("status", "queued".into()), ("stage", "retry_waiting".into())]);
                assert_holds(&request, &[("hold.reason", "inactive".into())]);
            }
            assert!(!retry.dispatch.source.operations().contains(&"publish"));
        }
    });
}

#[test]
fn a_retry_starts_once_its_ticket_is_read_in_the_work_states() {
    on_paused_clock(async || {
        let test = "starts the retry once its ticket read back is still in the work states";
        let Some(retry) = Retry::new(test).await else { return };
        retry.start().await;
        retry.assert_reads(1);
    });
}

#[test]
fn a_retry_whose_ticket_cannot_be_read_waits_for_the_next_one_and_changes_nothing_else() {
    on_paused_clock(async || {
        let test = "starts nothing while the read fails, changing nothing but the retry wait, and starts once a read \
                    succeeds";
        let Some(retry) = Retry::new(test).await else { return };
        let dispatch = &retry.dispatch;
        let before = retry.request().await;
        dispatch.tracker.fetched.set(|_| fail(Code::ProviderUnavailable));
        let outcome = retry.step().await;
        // It waits for its next attempt, as Symphony's retry whose refresh failed does (SPEC 16.6).
        let waiting = retry.run().await;
        assert_holds(&waiting, &waits_for_a_retry(&retry.conductor));
        assert_eq!(number_at(&waiting, "retry.failures"), number_at(&retry.waiting, "retry.failures") + 1);
        let due_at = number_at(&waiting, "retry.dueAt");
        assert!(due_at > dispatch.clock.now());
        assert_eq!(outcome, StepOutcome::Wait { until: due_at });
        retry.assert_rounds(0);
        let unchanged = |path| (path, at(&before, path).clone());
        assert_holds(&retry.request().await, &[unchanged("state"), unchanged("ticket"), ("hold", Value::Null)]);

        dispatch.tracker.fetched.clear();
        dispatch.clock.until(due_at).await;
        retry.start().await;
    });
}

/// The queued code work of a subtask, the schema's, of ticket 701's request, which is split in two.
struct Subtask {
    dispatch: Arc<Dispatch>,
    parent: String,
    run: String,
}

impl Subtask {
    async fn new(test: &str, call: &str) -> Option<Subtask> {
        let dispatch = Dispatch::at(test, call, |all| all).await?;
        dispatch.tracker.set_ticket("701", ticket("Todo", 1));
        let is_parent = |request: &Object| {
            text_at(request, "source.objectId") == "701" && text_at(request, "origin") != "subtask"
        };
        let parent = dispatch.one(Kind::Requests, is_parent).await;
        assert_holds(&parent, &[("state", "split".into())]);
        let run = text_at(&dispatch.one(Kind::Runs, is_code_work).await, "id");
        Some(Subtask { dispatch, parent: text_at(&parent, "id"), run })
    }
}

#[test]
fn the_work_of_a_subtask_starts_on_one_read_of_its_parents_ticket() {
    on_paused_clock(async || {
        for state in ["Done", "Backlog", "Todo"] {
            let test = format!(
                "reads its parent ticket once before the tick of a pass an announcement starts, which finds it {state}"
            );
            let Some(subtask) = Subtask::new(&test, "dispatchPass").await else { return };
            let dispatch = &subtask.dispatch;
            dispatch.runner.hold();
            dispatch.tracker.set_ticket("701", ticket(state, 1));
            dispatch.pass(PassOptions { is_notified: true, budget_ms: 0, ..PassOptions::default() }).await;
            // The subtask has no ticket of its own.
            assert_eq!(tickets_read(&dispatch.tracker.reads()), [["701"]]);
            let run = dispatch.record(Kind::Runs, &subtask.run).await;
            let parent = dispatch.record(Kind::Requests, &subtask.parent).await;
            let (status, parent_holds): (&str, &[(&str, Value)]) = match state {
                "Done" => ("cancelled", &[("state", "cancelled".into())]),
                "Backlog" => ("queued", &[("state", "split".into()), ("hold.reason", "inactive".into())]),
                _ => ("running", &[("state", "split".into()), ("hold", Value::Null)]),
            };
            assert_holds(&run, &[("status", status.into())]);
            assert_holds(&parent, parent_holds);
            let is_started = dispatch.conductors.started_runs().contains(&subtask.run);
            assert_eq!(is_started, state == "Todo", "{state}");
        }
    });
}

#[test]
fn a_subtasks_retry_starts_no_round_once_its_parents_ticket_closed() {
    on_paused_clock(async || {
        let test = "reads its parent ticket before a retry its conductor claims, and starts no round once that moved to \
                    Done";
        let Some(subtask) = Subtask::new(test, "runs.advance").await else { return };
        let retry = Retry::of(subtask.dispatch, subtask.run).await;
        retry.dispatch.tracker.set_ticket("701", ticket("Done", 1));
        assert_eq!(retry.step().await, StepOutcome::End);
        retry.assert_reads(1);
        retry.assert_rounds(0);
        assert_holds(&retry.run().await, &[("status", "cancelled".into())]);
    });
}
