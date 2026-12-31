//! How a segment that did not finish its round ends: waiting for a retry, or with the outcome its failure gives the run.

use base::{Error, Result};
use cstore::{Project, ProjectStatus, Run, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{
    Code, FACTORY_RETRY_BACKOFF_MS, MODEL_OUTPUT_REJECTED_STAGE, ModelOutputRejected, REVIEW_UNVERIFIED_STAGE,
    SNAPSHOT_TOO_LARGE_REASON, SNAPSHOT_TOO_LARGE_STAGE, SnapshotTooLarge, code_of, run_ended,
};
use jsjson::{Value, obj};
use liquid::TemplateError;
use platform::LogKeys;
use records::{Entry, required};
use reviewtier::is_pull_task;
use rules::budget::{ended_active_time, run_budget, tokens_reached, used};
use store::atomic;
use workscope::ticket::retry_delay_ms;

use crate::support::{
    HELD_REASON, ISOLATION_REASON, InfrastructureRetry, MODEL_OUTPUT_REJECTED_REASON, REVIEW_UNVERIFIED_REASON,
    is_requeued, stopped_held, template_reason,
};
use crate::{Runs, values};

pub(crate) const TIME_EXHAUSTED_REASON: &str = "누적 활성 실행시간 한도에 도달했습니다.";
pub(crate) const TOKENS_EXHAUSTED_REASON: &str = "누적 토큰 한도에 도달했습니다.";

/// How a run whose execution failed ends.
struct FailedEnd {
    status: RunStatus,
    stage: String,
    reason: String,
    /// Kept on a run that ends on its template, also once its changes are delivered as a draft.
    template_error: Option<String>,
}

impl FailedEnd {
    fn failed(stage: &str, reason: impl Into<String>) -> FailedEnd {
        let (stage, reason) = (stage.to_owned(), reason.into());
        FailedEnd { status: RunStatus::Failed, stage, reason, template_error: None }
    }

    /// The end the failure itself gives, whatever else holds of the run.
    fn of(failure: &Error, code: Code) -> FailedEnd {
        if let Some(rejected) = failure.find::<ModelOutputRejected>() {
            if rejected.unverified.is_empty() {
                return FailedEnd::failed(MODEL_OUTPUT_REJECTED_STAGE, MODEL_OUTPUT_REJECTED_REASON);
            }
            let causes = rejected.unverified.join(" ");
            return FailedEnd::failed(REVIEW_UNVERIFIED_STAGE, format!("{REVIEW_UNVERIFIED_REASON} {causes}"));
        }
        if failure.has::<SnapshotTooLarge>() {
            return FailedEnd::failed(SNAPSHOT_TOO_LARGE_STAGE, SNAPSHOT_TOO_LARGE_REASON);
        }
        if let Some(template) = failure.find::<TemplateError>() {
            let reason = template_reason(*template);
            let template_error = Some(reason.clone());
            return FailedEnd { template_error, ..FailedEnd::failed("template_error", reason) };
        }
        FailedEnd::failed(code.as_str(), code.as_str())
    }
}

/// What stands around a run whose execution failed.
struct Circumstances {
    is_project_active: bool,
    request: Option<Entry<WorkRequest>>,
    has_spent_time: bool,
    has_spent_tokens: bool,
}

impl Circumstances {
    fn request(&self) -> Option<&WorkRequest> {
        self.request.as_ref().map(|request| &request.value)
    }

    /// How the run ends with the failure: unconfirmed, cancelled — held when its request's hold stopped it — or failed.
    fn end(&self, run: &Run, failure: &Error, code: Code) -> FailedEnd {
        let is_cancelled = is_cancelled(run, self.request(), self.is_project_active);
        let of_failure = FailedEnd::of(failure, code);
        let status = match code {
            Code::OutcomeUnknown => RunStatus::Unknown,
            _ if is_cancelled => RunStatus::Cancelled,
            _ => RunStatus::Failed,
        };
        // A pull request round whose runner saw it cross an isolation boundary stops for manual review, as a change run's round
        // does; its recorded attempt keeps the round's changes as evidence.
        let is_violated = code != Code::OutcomeUnknown
            && !is_cancelled
            && is_pull_task(run.kind)
            && run.attempts.last().is_some_and(|attempt| attempt.isolation_violated == Some(true));
        let spent_time = self.has_spent_time.then_some(TIME_EXHAUSTED_REASON);
        let spent = spent_time.or(self.has_spent_tokens.then_some(TOKENS_EXHAUSTED_REASON));
        let end = if is_cancelled && stopped_held(run, self.request(), self.is_project_active) {
            // Work stopped by its request's hold waits for the ticket's return instead of looking cancelled.
            FailedEnd::failed("held", HELD_REASON)
        } else if is_violated {
            FailedEnd::failed("isolation_violation", ISOLATION_REASON)
        } else if let Some(reason) = spent {
            FailedEnd::failed("budget_exhausted", reason)
        } else {
            of_failure
        };
        if code == Code::OutcomeUnknown {
            let stage = "termination_unknown".to_owned();
            return FailedEnd { status, stage, template_error: None, ..end };
        }
        FailedEnd { status, ..end }
    }
}

/// Whether the work's cancellation is recorded, its project is no longer active or its request was cancelled.
pub(crate) fn is_cancelled(run: &Run, request: Option<&WorkRequest>, is_project_active: bool) -> bool {
    let is_request_cancelled = request.is_some_and(|request| request.state == WorkRequestState::Cancelled);
    run.cancel_requested || !is_project_active || is_request_cancelled
}

impl Runs {
    /// Moves a due retry whose ticket could not be read before its claim to its next attempt, after the next attempt's wait;
    /// nothing else of the work changes, and the audit records `run.retry_scheduled`. Answers when that attempt is due, or None
    /// when the work no longer waits for a retry.
    pub(crate) async fn postpone_retry(&self, ctx: &Ctx, run_id: &str) -> Result<Option<f64>> {
        let store = &*self.context.store;
        let postponing = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            let is_waiting = run.status == RunStatus::Queued && run.stage == "retry_waiting";
            let Some(retry) = run.retry.get().filter(|_| is_waiting) else { return Ok(None) };
            let failures = retry.failures + 1.0;
            let due_at = self.now() + retry_delay_ms(failures as u32, retry_cap(run));
            let postponed = current.object().clone();
            let postponed = postponed.with("retry", obj! { "failures" => failures, "dueAt" => due_at });
            self.put_run(&ctx, postponed.with("updatedAt", self.now()), run.revision).await?;
            store.audit(&ctx, &run.project_id, &run.actor_id, "run.retry_scheduled", run_id, self.context.now())?;
            Ok(Some(due_at))
        });
        postponing.await
    }

    /// Parks a run whose round ended in an infrastructure failure before its work started: it waits as queued in
    /// `retry_waiting` until 10 s × 2^(n − 1) after the failure (n consecutive failures), capped by its profile's retry wait,
    /// and the round and active time it used are given back. The due time and the count are durable, so a restart keeps them;
    /// the audit records `run.retry_scheduled` and the operational log the retry.
    ///
    /// Work that was cancelled, held or whose project stopped meanwhile ends as it would have (false); work requeued meanwhile
    /// — cancelled and resumed by someone else while it waited for a worker — belongs to its next claim (true, nothing
    /// written).
    pub(crate) async fn schedule_retry(
        &self,
        ctx: &Ctx,
        run_id: &str,
        failure: InfrastructureRetry,
    ) -> Result<bool> {
        enum Scheduled {
            Requeued,
            Refused,
            Parked(Entry<Run>, Option<Entry<WorkRequest>>),
        }
        let store = &*self.context.store;
        let scheduling = atomic(store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if is_requeued(run) {
                return Ok(Scheduled::Requeued);
            }
            let request = self.request_of(&ctx, run).await?;
            let project = required::<Project>(&ctx, store, &run.project_id).await?.value;
            let stopping = request.as_ref().map(|request| &request.value);
            let is_held = stopping.is_some_and(|request| request.hold.is_value());
            if is_held || is_cancelled(run, stopping, project.status == ProjectStatus::Active) {
                return Ok(Scheduled::Refused);
            }
            let earlier = run.retry.get().map_or(0.0, |retry| retry.failures);
            let now = self.now();
            // Waiting for the daily token window is no failure.
            let (failures, wait) = if failure.is_window {
                (earlier, retry_cap(run).unwrap_or(FACTORY_RETRY_BACKOFF_MS.default as f64))
            } else {
                (earlier + 1.0, retry_delay_ms((earlier + 1.0) as u32, retry_cap(run)))
            };
            let parked = current
                .object()
                .clone()
                .with("status", RunStatus::Queued.as_str())
                .with("stage", "retry_waiting")
                .with("reason", failure.code.as_str())
                .with("activeMs", failure.active_ms)
                .with("activeSince", Value::Null)
                .with("rounds", failure.rounds)
                .with("retry", obj! { "failures" => failures, "dueAt" => now + wait })
                .with("updatedAt", now);
            let parked = self.put_run(&ctx, parked, run.revision).await?;
            store.audit(&ctx, &run.project_id, &run.actor_id, "run.retry_scheduled", run_id, self.context.now())?;
            Ok(Scheduled::Parked(parked, request))
        });
        let (parked, request) = match scheduling.await? {
            Scheduled::Requeued => return Ok(true),
            Scheduled::Refused => return Ok(false),
            Scheduled::Parked(parked, request) => (parked.value, request),
        };
        let retry = parked.retry.get();
        let keys = LogKeys {
            failures: retry.map(|retry| retry.failures),
            due_at: retry.map(|retry| retry.due_at),
            ..log_keys(&parked, request.as_ref(), failure.code.as_str())
        };
        self.context.log("run.retry_scheduled", keys);
        Ok(true)
    }

    /// Records the end of work whose execution failed and was neither retried nor detached (see [`Circumstances::end`]).
    ///
    /// Answers whether an earlier write had already ended the work. An end someone else recorded (a confirmation of an unclear
    /// end, a settlement) stands: a late outcome of this execution, such as a start refused because that end settled its
    /// record, never rewrites it. Work requeued meanwhile is left to its next claim.
    #[doc(hidden)]
    pub async fn record_failed_end(&self, ctx: &Ctx, run_id: &str, failure: &Error) -> Result<bool> {
        let retry = failure.find::<InfrastructureRetry>();
        let code = retry.map_or_else(|| code_of(failure), |retry| retry.code);
        let template = failure.find::<TemplateError>();
        let recording = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let run = &current.value;
            if is_requeued(run) {
                return Ok((false, None));
            }
            if run_ended(run.status) {
                return Ok((true, None));
            }
            let circumstances = self.circumstances(&ctx, run).await?;
            let end = circumstances.end(run, failure, code);
            let now = self.now();
            let mut ended = ended_active_time(current.object().clone(), run, now)
                .with("status", end.status.as_str())
                .with("stage", end.stage)
                .with("reason", end.reason);
            if let Some(template_error) = end.template_error {
                ended.set("templateError", template_error);
            }
            // Only consecutive infrastructure failures count towards the next wait.
            if current.object().truthy("retry") {
                ended.set("retry", Value::Null);
            }
            self.put_run(&ctx, ended.with("updatedAt", now), run.revision).await?;
            Ok((false, Some((current, circumstances.request))))
        });
        let (is_ended_before, ended) = recording.await?;
        if let (Some(template), Some((run, request))) = (template, ended) {
            let code = template.to_string();
            self.context.log("run.template_failed", log_keys(&run.value, request.as_ref(), &code));
        }
        Ok(is_ended_before)
    }

    async fn circumstances(&self, ctx: &Ctx, run: &Run) -> Result<Circumstances> {
        let runs = self.listed_runs(ctx, Some(&run.project_id)).await?;
        let used = used(values(&runs), run, self.now())?;
        let request = self.request_of(ctx, run).await?;
        let project = required::<Project>(ctx, &*self.context.store, &run.project_id).await?.value;
        Ok(Circumstances {
            is_project_active: project.status == ProjectStatus::Active,
            request,
            has_spent_time: used.active_ms >= run_budget(run).limits.active_ms,
            has_spent_tokens: tokens_reached(values(&runs), run),
        })
    }
}

/// The profile's cap of the wait before an infrastructure retry; None for the default.
fn retry_cap(run: &Run) -> Option<f64> {
    run.profile.factory.as_ref()?.agent.as_ref()?.retry_backoff_max_ms
}

fn log_keys<'a>(run: &'a Run, request: Option<&'a Entry<WorkRequest>>, code: &'a str) -> LogKeys<'a> {
    LogKeys {
        project_id: Some(&run.project_id),
        request_id: run.request_id.as_deref(),
        ticket: request.and_then(ticket_identifier),
        run_id: Some(&run.id),
        code: Some(code),
        ..LogKeys::default()
    }
}

/// The human identifier of the request's ticket.
fn ticket_identifier(request: &Entry<WorkRequest>) -> Option<&str> {
    request.value.ticket.get()?.identifier.as_deref()
}
