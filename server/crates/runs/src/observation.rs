//! What others see of the runs' executions: their operational log, their agent traces and their ends. None of it ever changes
//! or fails the work it describes.

use std::panic::{AssertUnwindSafe, catch_unwind};

use base::Result;
use cstore::{Run, RunStatus, WorkRequest};
use ctx::Ctx;
use domain::run_ended;
use futures::FutureExt;
use platform::LogKeys;
use ports::ModelCallRound;
use records::{Entry, listed_objects, stored};
use store::Kind;

use crate::support::{CollectedRound, Collecting, named};
use crate::{ExecutionEnd, Runs, values};

/// Waits for a follow-up whose failure, a panic too, never changes the work it follows.
pub(crate) async fn observe(follow_up: impl Future<Output = Result<()>>) {
    let _ = AssertUnwindSafe(follow_up).catch_unwind().await;
}

impl Runs {
    /// Writes the operational log of an execution's end, keyed by request, ticket, run and the last runtime session.
    pub(crate) async fn log_end(&self, ctx: &Ctx, run: &Entry<Run>) {
        if self.context.logging() {
            // An end whose keys cannot be read is not logged.
            let _ = self.write_end(ctx, &run.value).await;
        }
    }

    async fn write_end(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let store = &*self.context.store;
        let request_id = named(&run.request_id);
        let request = match request_id {
            Some(id) => stored::<WorkRequest>(ctx, store, id).await?.map(|request| request.value),
            None => None,
        };
        let executions = listed_objects(ctx, store, Kind::RuntimeExecutions, Some(&run.project_id)).await?;
        let own = executions
            .iter()
            .filter(|execution| execution.string("runId").is_some_and(|run_id| run_id == run.id.as_str()));
        // The latest execution, the store's first among equals.
        let latest = own.reduce(|latest, execution| {
            let created_at = |execution: &jsjson::Object| execution.number("createdAt").unwrap_or_default();
            if created_at(execution) > created_at(latest) { execution } else { latest }
        });
        let ticket = request.as_ref().and_then(|request| request.ticket.get());
        let session_id = latest.map(|execution| execution.text("sessionId"));
        self.context.log(
            "run.ended",
            LogKeys {
                project_id: Some(&run.project_id),
                request_id,
                ticket: ticket.and_then(|ticket| ticket.identifier.as_deref()),
                run_id: Some(&run.id),
                session_id: session_id.as_deref(),
                code: Some(if run.status == RunStatus::Completed { "completed" } else { &run.stage }),
                ..LogKeys::default()
            },
        );
        Ok(())
    }

    /// Hands the model calls the runner reported for the run's executions to their agent traces, once the rounds' outcome is
    /// recorded.
    pub(crate) async fn trace_rounds(&self, ctx: &Ctx, run_id: &str, rounds: Vec<ModelCallRound>) {
        let Some(follower) = self.follower() else { return };
        for round in rounds {
            observe(async {
                let run = self.required_run(ctx, run_id).await?;
                follower.round_recorded(ctx, &run.value, round).await
            })
            .await;
        }
    }

    /// Hands the rounds a call collected without following their executions — restart recovery, a sweep or a read of an unclear
    /// end — to their agent traces as interrupted rounds, once their work's outcome is recorded: a run's round to the run's
    /// trace, a review of no run to its validation's.
    pub async fn trace_collected(&self, ctx: &Ctx, collected: &Collecting) {
        for CollectedRound { run_id, round } in collected.take() {
            if let Some(run_id) = named(&run_id) {
                self.trace_rounds(ctx, run_id, vec![round]).await;
            } else if let Some(follower) = self.follower() {
                observe(follower.review_collected(ctx, round)).await;
            }
        }
    }

    /// Observes where a run's execution stopped (see [`RunFollower::execution_ended`](crate::RunFollower::execution_ended)).
    pub(crate) fn observe_end(&self, run: &Run, end: ExecutionEnd) {
        if let Some(follower) = self.follower() {
            let _ = catch_unwind(AssertUnwindSafe(|| follower.execution_ended(run, end)));
        }
    }

    /// Counts, once each, the runs among `runs` that a committed write of this service ended without an execution of theirs
    /// stopping here: a cancellation, a replacement, a claim that refused them, or a confirmed or settled end. No span goes
    /// with them, and no first round, which only the step that recorded it counts.
    pub(crate) fn observe_ends(&self, runs: &[Entry<Run>]) {
        for run in values(runs).filter(|run| run_ended(run.status)) {
            let earlier_rounds = run.attempts.len() as f64;
            self.observe_end(run, ExecutionEnd { started: None, earlier_rounds, ended: true, first_end: true });
        }
    }
}
