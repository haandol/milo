//! One execution as the runner knows it: what the runtime says of it, its output, and how it is ended.

use std::sync::LazyLock;

use base::Result;
use bytes::Bytes;
use cruntime::{
    OUTPUT_MAX_BYTES, RuntimeControl, RuntimeControlOperation as Operation, RuntimeError, RuntimeObservation,
    RuntimeObservationPhase as ReportedPhase, RuntimeObservationState as ReportedState, RuntimeOutput,
};
use cstore::{
    RuntimeExecution, RuntimeExecutionKind as ExecutionKind, RuntimeExecutionPhase as Phase,
    RuntimeExecutionState as State, RuntimeExecutionUnanswered as Unanswered,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Value, obj};
use regex::Regex;
use rt_grants::ObjectKind;
use sha2::{Digest, Sha256};

use crate::failures::{abortable, public_code};
use crate::protocol::is_revision;
use crate::runner::Shared;
use crate::transport::Reply;

/// How soon a step that follows the work reads its status again after a read: the poll, and the authority and output
/// reads before the next status read. A longer pause between two failed reads (the state machine's wait between steps, a
/// lost or replaced conductor) had no step reading, so it never counts as unanswered time.
const READ_PAUSE_MS: f64 = 5_000.0;

static DIGEST: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern("^[a-f0-9]{64}$"));

/// An execution whose record exists, which a call sent or follows.
pub struct Execution {
    pub record: RuntimeExecution,
    /// The start may have reached the runtime, so the work may run.
    pub may_have_started: bool,
    /// The runtime confirmed that the execution ended.
    pub is_terminated: bool,
    /// What the runtime last reported.
    pub observed: Option<RuntimeObservation>,
    pub output: Option<RuntimeOutput>,
    /// The session no longer holds the execution, as a release that replaced it confirms; it never ran out.
    pub is_lost: bool,
    /// The step stopped the work because its status reads went unanswered for the stall time.
    pub is_silent: bool,
}

impl Execution {
    /// An execution that was recorded and not sent yet.
    pub fn prepared(record: RuntimeExecution) -> Execution {
        Execution {
            record,
            may_have_started: false,
            is_terminated: false,
            observed: None,
            output: None,
            is_lost: false,
            is_silent: false,
        }
    }

    /// The sent execution of a record, to follow or to end it.
    pub fn sent(record: RuntimeExecution) -> Execution {
        let is_terminated = record.terminated;
        Execution { may_have_started: true, is_terminated, ..Execution::prepared(record) }
    }
}

/// Whether a record's execution ended for good.
pub fn is_closed(record: &RuntimeExecution) -> bool {
    record.state == State::Finished && record.terminated
}

pub fn digest_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Refuses a record whose object keys are not its own job's, or whose digest or image revision is none (`conflict`).
pub fn ensure_identity(record: &RuntimeExecution) -> Result<()> {
    let is_own = |key: &str, kind: ObjectKind| rt_grants::key(&record.id, kind).is_ok_and(|own| own == key);
    ensure(
        is_own(&record.input_key, ObjectKind::Input)
            && is_own(&record.output_key, ObjectKind::Output)
            && DIGEST.is_match(&record.input_digest)
            && is_revision(&record.image_revision),
        Code::Conflict,
    )
}

/// The runtime's observation of the record's execution: one of another execution, session, input or image is a
/// conflict, and so is an ended state without a confirmed termination and upload.
pub fn observation_of(reply: Reply, record: &RuntimeExecution) -> Result<RuntimeObservation> {
    let Reply::Observation(observed) = reply else { Err(Code::ProviderUnavailable)? };
    ensure(
        observed.work_id == record.id
            && observed.session_id == record.session_id
            && observed.input_digest == record.input_digest
            && observed.revision == record.image_revision,
        Code::Conflict,
    )?;
    let is_ended =
        matches!(observed.state, ReportedState::Succeeded | ReportedState::Failed | ReportedState::Cancelled);
    ensure(!is_ended || (observed.terminated && observed.upload.is_some()), Code::Conflict)?;
    Ok(observed)
}

/// The exact status or cancel control of the record's execution.
pub fn command(record: &RuntimeExecution, operation: Operation) -> RuntimeControl {
    RuntimeControl {
        version: 1,
        expected_revision: record.image_revision.clone(),
        work_id: Some(record.id.clone()),
        input_digest: Some(record.input_digest.clone()),
        ..RuntimeControl::new(operation)
    }
}

/// The order to stop the execution's model process as stalled, if it stayed quiet for the pinned stall time.
pub fn stall_order(record: &RuntimeExecution) -> RuntimeControl {
    RuntimeControl { quiet_ms: Some(record.stall_ms as i64), ..command(record, Operation::Stall) }
}

/// The unanswered time with one more failed read, sent at `read_at` and given up at `at`: the read itself, and the pause
/// since the previous failed read when that was one step's pause between reads (see [`READ_PAUSE_MS`]).
pub fn unanswered(record: &RuntimeExecution, read_at: i64, at: i64) -> Unanswered {
    let (read_at, at) = (read_at as f64, at as f64);
    let read_ms = js::max(0.0, at - read_at);
    let Some(prior) = record.unanswered.get() else { return Unanswered { ms: read_ms, at } };
    let pause = read_at - prior.at;
    let counted = if (0.0..=READ_PAUSE_MS).contains(&pause) { pause } else { 0.0 };
    Unanswered { ms: prior.ms + read_ms + counted, at }
}

/// The step an execution's record shows for the one the runtime reports.
fn recorded_phase(reported: ReportedPhase) -> Phase {
    match reported {
        ReportedPhase::Checking => Phase::Checking,
        ReportedPhase::Evaluating => Phase::Evaluating,
        ReportedPhase::Modifying => Phase::Modifying,
        ReportedPhase::Planning => Phase::Planning,
    }
}

/// The record's output in `body`. Object existence alone is not success: the output must be the record's job's, on its
/// image, terminated, of its kind of work, and the bytes the runtime reported uploading.
fn read_output(
    body: &[u8],
    record: &RuntimeExecution,
    observed: Option<&RuntimeObservation>,
) -> Result<RuntimeOutput> {
    ensure(body.len() <= OUTPUT_MAX_BYTES, Code::ProviderUnavailable)?;
    if let Some(upload) = observed.and_then(|observed| observed.upload.as_ref()) {
        ensure(body.len() as i64 == upload.bytes && digest_of(body) == upload.sha256, Code::Conflict)?;
    }
    ensure(std::str::from_utf8(body).is_ok(), Code::Conflict)?;
    // Reading text drops a leading byte order mark.
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    let output: RuntimeOutput = cruntime::decode(body).map_err(|_| Code::Conflict)?;
    let is_of_kind = output.result.as_ref().is_none_or(|result| match record.kind {
        ExecutionKind::Perform => result.candidate.is_some(),
        ExecutionKind::Assess => result.review.is_some(),
        ExecutionKind::Check => result.checks.is_some() && result.candidate.is_none(),
    });
    ensure(
        output.work_id == record.id
            && output.input_digest == record.input_digest
            && output.revision == record.image_revision
            && output.terminated
            && is_of_kind,
        Code::Conflict,
    )?;
    Ok(output)
}

impl Shared {
    /// The record's canonical output; None while there is none.
    async fn output(
        &self,
        ctx: &Ctx,
        record: &RuntimeExecution,
        observed: Option<&RuntimeObservation>,
    ) -> Result<Option<RuntimeOutput>> {
        ensure_identity(record)?;
        let (artifacts, waiting, key) = (self.artifacts.clone(), ctx.clone(), record.output_key.clone());
        let body: Option<Bytes> = abortable(ctx, async move { artifacts.result(&waiting, &key).await }).await?;
        body.map(|body| read_output(&body, record, observed)).transpose()
    }

    /// Takes in what the runtime answered of the execution and records what changed. The reported step is display only:
    /// it is kept while the execution runs and cleared once it ends.
    pub async fn observe(&self, ctx: &Ctx, execution: &mut Execution, reply: Reply) -> Result<()> {
        let Execution { record, is_terminated, observed: last, .. } = execution;
        let observed = last.insert(observation_of(reply, record)?);
        *is_terminated |= observed.terminated;
        let reported_start = observed.started_at.map(|at| at as f64);
        let is_same_run =
            reported_start.zip(record.started_at).is_none_or(|(reported, recorded)| reported == recorded);
        ensure(is_same_run, Code::Conflict)?;
        if observed.terminated {
            self.places.confirm(&record.id);
        }
        let started_at = reported_start.or(record.started_at);
        let state = match observed.state {
            ReportedState::Unknown => State::Unknown,
            _ if started_at.is_none() => State::Sent,
            _ => State::Running,
        };
        let is_running = state == State::Running && !observed.terminated;
        let reported_phase = observed.phase.get().map(|phase| recorded_phase(*phase));
        let phase = reported_phase.or(record.phase.get().copied()).filter(|_| is_running);
        let is_unchanged = record.state == state
            && record.terminated == *is_terminated
            && record.started_at == started_at
            && record.phase.get().copied() == phase
            && !record.unanswered.is_value();
        if is_unchanged {
            return Ok(());
        }
        let has_run = observed.started_at.is_some() || observed.terminated;
        let active_ms = if has_run { Some(observed.active_ms as f64) } else { record.active_ms };
        let completed_at = observed.completed_at.map(|at| at as f64).or(record.completed_at);
        let changes = obj! {
            "state" => state.as_str(),
            "terminated" => *is_terminated,
            "activeMs" => Value::or_null(active_ms),
            "startedAt" => Value::or_null(started_at),
            "completedAt" => Value::or_null(completed_at),
            "phase" => Value::or_null(phase.map(|phase| phase.as_str())),
            // An answer ends the span of unanswered reads.
            "unanswered" => Value::Null,
        };
        *record = self.records.save(ctx, record, changes).await?;
        Ok(())
    }

    /// Reads the execution's output and records its end; false while there is none.
    pub async fn collect(&self, ctx: &Ctx, execution: &mut Execution) -> Result<bool> {
        let Some(output) = self.output(ctx, &execution.record, execution.observed.as_ref()).await? else {
            return Ok(false);
        };
        execution.is_terminated = true;
        let output = execution.output.insert(output);
        let record = &execution.record;
        self.places.end(&record.id);
        let state = match output.error {
            Some(RuntimeError::OutcomeUnknown) => State::Unknown,
            _ => State::Finished,
        };
        let observed = execution.observed.as_ref();
        let started_at = observed.and_then(|observed| observed.started_at).map(|at| at as f64);
        let completed_at = observed.and_then(|observed| observed.completed_at).map(|at| at as f64);
        let changes = obj! {
            "phase" => Value::Null,
            "state" => state.as_str(),
            "terminated" => true,
            "collected" => true,
            "activeMs" => output.active_ms,
            "startedAt" => Value::or_null(started_at.or(record.started_at)),
            "completedAt" => Value::or_null(completed_at.or(record.completed_at)),
        };
        execution.record = self.records.save(ctx, record, changes).await?;
        Ok(true)
    }

    /// Ends the execution within `ctx`, one deadline that covers cancellation, result reconciliation and stop; a stop never
    /// proves that it ended. A started execution without an output is cancelled exactly and given the rest of the
    /// deadline to upload its result; one whose end stays unconfirmed is recorded unknown and keeps its place.
    /// `stops_session` is false for a session another execution uses or may use, which is left running.
    pub async fn end(&self, ctx: &Ctx, execution: &mut Execution, stops_session: bool) {
        if !execution.may_have_started {
            execution.is_terminated = true;
            self.places.confirm(&execution.record.id);
            let changes = obj! { "state" => "finished", "terminated" => true, "activeMs" => 0 };
            let _ = self.records.save(ctx, &execution.record, changes).await;
        } else if execution.output.is_none() && !execution.is_lost {
            // A lost execution's record is already ended, and nothing of it remains to cancel or collect.
            self.reconcile(ctx, execution).await;
        }
        if stops_session && self.is_on_target(&execution.record) && !ctx.is_ended() {
            self.stop_session(ctx, &execution.record.session_id, &execution.record.id).await;
        }
    }

    /// Cancels the execution exactly and collects what it left. No failure here replaces the one that ended the call.
    async fn reconcile(&self, ctx: &Ctx, execution: &mut Execution) {
        let _ = self.collect(ctx, execution).await;
        if execution.output.is_none() && !execution.is_terminated && self.is_on_target(&execution.record) {
            // An acknowledged cancellation is no evidence that the execution ended.
            let cancel = command(&execution.record, Operation::Cancel);
            let _ = self.ask(ctx, execution, cancel).await;
        }
        // The runtime may be uploading after confirming termination: its canonical result gets the remaining grace.
        while execution.output.is_none() && !ctx.is_ended() {
            let collected = self.collect(ctx, execution).await;
            let is_conflict = collected.is_err_and(|error| public_code(&error) == Some(Code::Conflict));
            if execution.output.is_some() || is_conflict || !execution.is_terminated {
                break;
            }
            let _ = ctx.sleep(self.poll).await;
        }
        if execution.output.is_none() {
            let changes = obj! { "state" => "unknown", "terminated" => execution.is_terminated };
            let _ = self.records.save(ctx, &execution.record, changes).await;
            if !execution.is_terminated {
                self.places.unresolve(&execution.record.id);
            }
        }
    }

    /// Sends one control about the execution and takes in what the runtime answers of it.
    pub async fn ask(&self, ctx: &Ctx, execution: &mut Execution, control: RuntimeControl) -> Result<()> {
        let reply = self.invoke(ctx, &execution.record.session_id, control).await?;
        self.observe(ctx, execution, reply).await
    }
}
