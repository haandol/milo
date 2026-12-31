//! What the files of the runs feature share: the texts a run's owner reads, what a run's record says of its state, and how
//! one execution of a run is driven.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunKind, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use delivery::TicketWaits;
use domain::{Code, ensure};
use jsjson::{JsStr, Object, Value, obj};
use liquid::TemplateError;
use platform::{Context, random_uuid};
use ports::{CollectedRounds, ModelCallRound};
use store::Kind;

use crate::Runs;

/// How often a step checks the admission and cancellation of the work it follows, in milliseconds.
pub const STEP_CHECK_MS: u64 = 2_000;

pub(crate) const INTERRUPTED_ROUND: &str = "중단된 실행의 부분 결과입니다. 완료와 코드 반영은 미확인입니다.";
pub(crate) const UNACCEPTED_ROUND: &str = "실행 중 허가·요청 상태·근거 또는 대상 코드 버전이 바뀌어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다.";
pub(crate) const ISOLATION_ROUND: &str =
    "실행 격리를 벗어난 쓰기가 감지되어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다.";
/// Why a ticket's review ended without a verdict on a malformed model answer; a later attempt reviews it.
pub(crate) const MODEL_OUTPUT_REJECTED_REASON: &str =
    "모델 결과가 티켓 리뷰 형식에 맞지 않아 받아들이지 않았습니다. 남은 한도 안에서 다시 리뷰합니다.";
/// Begins why a ticket's review ended without a verdict when only Milo's own causes were left open; the causes follow, and a
/// later attempt reviews it.
pub(crate) const REVIEW_UNVERIFIED_REASON: &str =
    "Milo가 확인해야 할 원인만 남아 티켓 리뷰 판정을 기록하지 않았습니다. 남은 한도 안에서 다시 리뷰합니다. 원인:";
/// Why a run stopped after its runner saw a round cross an isolation boundary.
pub(crate) const ISOLATION_REASON: &str = "실행 격리를 벗어난 쓰기가 감지되어 실행을 중단했습니다. 이 라운드의 결과는 근거로만 남았으며 수동 검토가 필요합니다.";
/// Why work waits for its owner once the end of an execution that could not be confirmed is established.
pub(crate) const ENDED_REASON: &str = "확인하지 못했던 실행의 종료를 확인했습니다. 남은 한도로 재개할 수 있습니다.";
/// Why a run stopped while its request was held; the hold's release resumes it.
pub(crate) const HELD_REASON: &str =
    "원본 티켓이 작업 상태 밖으로 옮겨져 작업을 보류했습니다. 티켓이 돌아오면 이어서 진행합니다.";

/// Why a round did not start Codex: its work template failed to parse or to render.
pub(crate) fn template_reason(error: TemplateError) -> String {
    let verb = match error {
        TemplateError::Parse => "해석",
        TemplateError::Render => "렌더링",
    };
    format!("작업 지침 템플릿을 {verb}하지 못해 Codex를 시작하지 않았습니다 ({error}).")
}

/// The execution an earlier step started for the run and whose result nothing accepted yet; None when there is none. A
/// round's result is accepted with its execution's identity, by an attempt or as an accepted plan or evaluation execution.
pub(crate) fn attachable(run: &Run) -> Option<&str> {
    let work_id = run.work_id.get().map(String::as_str).filter(|id| !id.is_empty())?;
    let is_attempt = run.attempts.iter().any(|attempt| attempt.work_id.as_deref() == Some(work_id));
    let is_phase = run.phase_work_ids.iter().flatten().any(|id| id == work_id);
    (!is_attempt && !is_phase).then_some(work_id)
}

/// A round whose output a call collected without following its execution, with the run it belongs to (None for work of no
/// run).
#[derive(Clone, Debug, PartialEq)]
pub struct CollectedRound {
    pub run_id: Option<String>,
    pub round: ModelCallRound,
}

/// Keeps the rounds a runner reports as collected, in the order reported.
#[derive(Clone, Default)]
pub struct Collecting {
    rounds: Arc<Mutex<Vec<CollectedRound>>>,
}

impl Collecting {
    /// The report to hand to the runner.
    pub fn reporter(&self) -> CollectedRounds {
        let rounds = self.rounds.clone();
        Arc::new(move |round, run_id| {
            let collected = CollectedRound { run_id: run_id.map(str::to_owned), round };
            rounds.lock().unwrap_or_else(PoisonError::into_inner).push(collected);
        })
    }

    /// The rounds reported since they were last taken.
    pub fn take(&self) -> Vec<CollectedRound> {
        std::mem::take(&mut *self.rounds.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// A new conductor's record, unconfirmed until its own execution is known to exist.
pub(crate) fn new_conductor(now: f64) -> Result<Object> {
    Ok(obj! { "id" => random_uuid()?, "since" => now, "confirmed" => false, "step" => Value::Null })
}

/// Whether a run holds one of the installation's places for executing work and, for code changes, the single write
/// reservation of its repository. Running work holds both. Work whose end could not be confirmed keeps holding them, because
/// its process may still be executing or writing; only a confirmed end releases them. Work parked while the runner waits for
/// a free worker keeps them too, so the place and the reservation are still its own once the runner lets it start; that
/// waiting time is not counted as active time.
pub(crate) fn occupies_slot(run: &Run) -> bool {
    run.status == RunStatus::Running || matches!(&*run.stage, "termination_unknown" | "worker_waiting")
}

/// Whether work left the execution that claimed it: someone cancelled it while it waited for a free worker and resumed it, so
/// it is queued again for a fresh claim. The earlier execution must neither start it nor record an outcome over it.
pub(crate) fn is_requeued(run: &Run) -> bool {
    run.status == RunStatus::Queued && run.stage != "worker_waiting"
}

/// Whether a pull request task is a modifying round of its request: a conflict resolution or a CI repair.
pub(crate) fn modifies_pull(kind: RunKind) -> bool {
    matches!(kind, RunKind::PullLand | RunKind::PullRepair)
}

/// Whether stopped work ends held instead of cancelled: its request's hold was the only stop recorded on it, and neither its
/// project nor its request (None for work of none) ended meanwhile. The hold may have been released since.
pub(crate) fn stopped_held(run: &Run, request: Option<&WorkRequest>, is_project_active: bool) -> bool {
    run.cancel_requested
        && run.stopped_by_hold == Some(true)
        && is_project_active
        && request.is_none_or(|request| request.state != WorkRequestState::Cancelled)
}

/// The request a benchmark replay renders its work template over: its case's request revision as the case's run fixed it (the
/// run's `requestSnapshot`), with the ticket and times its comparison read when it started set over it, so every round of
/// both arms renders the same request. Other work, and a run without a snapshot, has no case request. A benchmark without the
/// case is `not_ready`, a missing one `not_found`.
pub(crate) async fn replayed_request(ctx: &Ctx, context: &Context, run: &Object) -> Result<Option<Object>> {
    let (Some(benchmark), Some(snapshot)) = (run.object("benchmark"), run.object("requestSnapshot")) else {
        return Ok(None);
    };
    let stored = context.store.require(ctx, Kind::Benchmarks, &benchmark.text("id")).await?;
    let stored = records::object(&stored)?;
    let case_key = benchmark.string("caseKey").unwrap_or(JsStr::new(""));
    let read = stored.object("caseRequests").map_or(&Value::Undefined, |requests| requests.member(case_key));
    ensure(read.truthy(), Code::NotReady)?;
    let mut replayed = snapshot.clone();
    for (key, value) in read.as_object().into_iter().flat_map(Object::iter) {
        replayed.set(key, value);
    }
    Ok(Some(replayed))
}

/// A round that ended in an infrastructure failure before its work started. It carries the run's usage when the round began,
/// so the failed attempt consumes neither a round nor active time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InfrastructureRetry {
    pub code: Code,
    pub active_ms: f64,
    pub rounds: f64,
    /// Whether the work waits for the installation's daily token window to fall below its cap: no failure, so it is counted
    /// as none and is due again after the profile's longest retry wait.
    pub is_window: bool,
}

impl fmt::Display for InfrastructureRetry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("infrastructure_retry")
    }
}

impl std::error::Error for InfrastructureRetry {}

/// Whether the run's accumulated usage is on record: its active time, a whole number of rounds and, unless it waits for a
/// runtime session, when its current active time began. Work without it is never charged as zero.
pub(crate) fn has_known_usage(run: &Run) -> bool {
    run.active_ms.is_finite()
        && run.rounds.is_finite()
        && run.rounds.fract() == 0.0
        && (run.active_since.is_some_and(f64::is_finite) || run.stage == "worker_waiting")
}

/// The cause a step's work is stopped with, naming when the termination grace began: the recorded cancellation or the
/// allowance's end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    pub since: f64,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("stop")
    }
}

impl std::error::Error for Stop {}

/// When the termination grace of a stopped run began: a cancelled run's from its recorded cancellation (never later than
/// now), not from when a worker noticed it; otherwise now.
pub(crate) fn stop_since(run: &Run, now: f64) -> f64 {
    match run.cancel_requested_at.get() {
        Some(at) if run.cancel_requested => js::min(now, *at),
        _ => now,
    }
}

/// Refuses work of the kind on the request as the decomposition rules do (see
/// [`decomposition_refusal`](requests::decomposition_refusal)).
pub(crate) async fn refuse_by_decomposition(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
    kind: RunKind,
    is_in_progress: bool,
) -> Result<()> {
    match requests::decomposition_refusal(ctx, &*context.store, request, kind, is_in_progress).await? {
        Some(code) => domain::fail(code),
        None => Ok(()),
    }
}

/// How one execution of a run is driven. The default starts the run's work and follows it to its end.
#[derive(Clone, Default)]
pub struct ExecutionStep {
    /// The run's round already began in an earlier execution and is followed, not admitted or counted again.
    pub is_resuming: bool,
    /// The execution an earlier step started, followed instead of starting new work.
    pub attach: Option<String>,
    /// Ends with a conductor's step, after which the work keeps running and the run is left as it is for the next step; None
    /// never ends.
    pub detach: Option<Ctx>,
    /// With `detach`: the step ends sooner, once the work it follows answered that it runs on (see
    /// [`Lifecycle::glance`](ports::Lifecycle::glance)).
    pub glance: bool,
}

/// The requests that wait for their ticket, as the delivery rules ask it of the tickets feature.
#[async_trait]
impl TicketWaits for Runs {
    async fn waits_for_ticket(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool> {
        tickets::waits_for_ticket(ctx, &*self.context.store, request).await
    }
}

/// The value, null when it is absent.
pub(crate) fn or_null(value: &Value) -> Value {
    if value.is_nullish() { Value::Null } else { value.clone() }
}

/// The items of a JSON list; none for a value that is no list.
pub(crate) fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_default()
}

/// The text, unless it is absent or empty: a reference a record leaves empty names nothing.
pub(crate) fn named(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.is_empty())
}
