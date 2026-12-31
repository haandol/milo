//! The dashboard's workflow canvas: its stages, the hand-offs between them, and where a run stands on them.

use cstore::{Run, RunKind, RunPhase, RunStatus, RuntimeExecution, RuntimeExecutionPhase};
use jsjson::{Object, Value, obj};

schemaset::text_enum! {
    /// A stage of the canvas, in workflow order.
    pub(crate) enum Stage {
        Intake = "intake",
        Analysis = "analysis",
        Decision = "decision",
        Plan = "plan",
        Change = "change",
        Checks = "checks",
        Evaluation = "evaluation",
        Delivery = "delivery",
        Tier = "tier",
        Approval = "approval",
        Fastlane = "fastlane",
        Merged = "merged",
    }

    /// What a hand-off between stages is.
    pub(crate) enum EdgeKind {
        /// The workflow's next stage.
        Flow = "flow",
        /// Back to an earlier stage.
        Repair = "repair",
        /// What a merge gives the next analysis.
        Feedback = "feedback",
    }

    /// The state of an item of the canvas.
    pub(crate) enum State {
        Active = "active",
        Queued = "queued",
        WaitingHuman = "waiting_human",
        /// The work ended without a result and waits for someone to resume or replace it.
        Stopped = "stopped",
        Done = "done",
    }
}

const EDGES: [(Stage, Stage, EdgeKind); 15] = [
    (Stage::Intake, Stage::Analysis, EdgeKind::Flow),
    (Stage::Analysis, Stage::Decision, EdgeKind::Flow),
    (Stage::Decision, Stage::Plan, EdgeKind::Flow),
    (Stage::Plan, Stage::Change, EdgeKind::Flow),
    (Stage::Change, Stage::Checks, EdgeKind::Flow),
    (Stage::Checks, Stage::Evaluation, EdgeKind::Flow),
    (Stage::Evaluation, Stage::Delivery, EdgeKind::Flow),
    (Stage::Delivery, Stage::Tier, EdgeKind::Flow),
    (Stage::Tier, Stage::Approval, EdgeKind::Flow),
    (Stage::Tier, Stage::Fastlane, EdgeKind::Flow),
    (Stage::Approval, Stage::Merged, EdgeKind::Flow),
    (Stage::Fastlane, Stage::Merged, EdgeKind::Flow),
    (Stage::Evaluation, Stage::Change, EdgeKind::Repair),
    (Stage::Evaluation, Stage::Plan, EdgeKind::Repair),
    (Stage::Merged, Stage::Analysis, EdgeKind::Feedback),
];

/// The stages as the dashboard answers them.
pub(crate) fn stages() -> Value {
    Stage::ALL.iter().map(|stage| obj! { "id" => stage.as_str(), "label" => stage.label() }).collect()
}

/// The hand-offs as the dashboard answers them.
pub(crate) fn edges() -> Value {
    let edges = EDGES.iter();
    edges
        .map(|(from, to, kind)| obj! { "from" => from.as_str(), "to" => to.as_str(), "kind" => kind.as_str() })
        .collect()
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Stage::Intake => "접수",
            Stage::Analysis => "요청 분석",
            Stage::Decision => "결정 확인",
            Stage::Plan => "계획",
            Stage::Change => "코드 수정",
            Stage::Checks => "개발 검사",
            Stage::Evaluation => "독립 평가",
            Stage::Delivery => "PR 전달",
            Stage::Tier => "리뷰 등급",
            Stage::Approval => "사람 승인",
            Stage::Fastlane => "바로 병합",
            Stage::Merged => "병합",
        }
    }
}

/// Where an item is on the canvas, since when, and what happens or is waited for there.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placement {
    pub stage: Stage,
    pub state: State,
    pub since: f64,
    pub activity: String,
    pub reason: Option<String>,
}

impl Placement {
    pub fn new(stage: Stage, state: State, since: f64, activity: impl Into<String>) -> Placement {
        Placement { stage, state, since, activity: activity.into(), reason: None }
    }

    pub fn because(self, reason: impl Into<String>) -> Placement {
        Placement { reason: Some(reason.into()), ..self }
    }

    /// The item with its place after what it has.
    pub fn of(&self, item: Object) -> Object {
        item.with("stage", self.stage.as_str())
            .with("state", self.state.as_str())
            .with("since", self.since)
            .with("activity", &self.activity)
            .with("reason", Value::or_null(self.reason.as_ref()))
    }
}

/// The state of a run that has not ended.
pub(crate) fn run_state(run: &Run) -> State {
    match run.status {
        RunStatus::AwaitingUser => State::WaitingHuman,
        RunStatus::Queued => State::Queued,
        _ => State::Active,
    }
}

/// Since when the run is where it is.
pub(crate) fn active_since(run: &Run) -> f64 {
    run.active_since.unwrap_or(run.updated_at)
}

/// The title of a run's kind of work.
pub(crate) fn kind_title(run: &Run) -> &'static str {
    match run.kind {
        RunKind::Baseline => "기준선 준비",
        RunKind::Ontology => "온톨로지 준비",
        RunKind::Analysis => "요청 분석",
        kind => kind.as_str(),
    }
}

/// Where an open run is on the canvas: by its kind, its recorded stage and the step its execution reported.
pub(crate) fn place(run: &Run, execution: Option<&RuntimeExecution>) -> Placement {
    let reason = (run.status == RunStatus::AwaitingUser).then(|| run.reason.as_ref().unwrap_or(&run.stage).clone());
    let at = |stage, activity: &str| Placement {
        reason: reason.clone(),
        ..Placement::new(stage, run_state(run), active_since(run), activity)
    };
    match run.kind {
        RunKind::Decision => at(Stage::Decision, "ADR 결정 초안 작성"),
        _ if run.stage == "scope_review" => at(Stage::Decision, "범위 밖 변경 · 결정 확인 대기"),
        RunKind::Change => place_change(run, execution, reason),
        RunKind::Review => at(Stage::Analysis, "패턴 리뷰"),
        _ => at(Stage::Analysis, kind_title(run)),
    }
}

/// Where a change run is: at its publication, at the step its execution reports, or at its recorded phase.
fn place_change(run: &Run, execution: Option<&RuntimeExecution>, reason: Option<String>) -> Placement {
    if run.stage == "publication_waiting" || run.status == RunStatus::AwaitingExternal {
        return Placement::new(Stage::Delivery, run_state(run), run.updated_at, "PR 게시");
    }
    let is_running = run.status == RunStatus::Running;
    let phase = run.phase.unwrap_or(RunPhase::Planning);
    // The plan and the evaluation belong to the build they come before or after; only a build adds a round.
    let round = run.attempts.len() + usize::from(is_running && phase == RunPhase::Building);
    let in_round = |step: &str| format!("{step} · {round}회차");
    let reported = execution.filter(|_| is_running).and_then(|execution| Some((execution, execution.phase.get()?)));
    if let Some((execution, step)) = reported {
        let stage = match step {
            RuntimeExecutionPhase::Planning => Stage::Plan,
            RuntimeExecutionPhase::Modifying => Stage::Change,
            RuntimeExecutionPhase::Checking => Stage::Checks,
            RuntimeExecutionPhase::Evaluating => Stage::Evaluation,
        };
        return Placement::new(stage, State::Active, execution.updated_at, in_round(stage.label()));
    }
    // Without a report the run is placed by its recorded phase, also while the next execution of that phase waits to start
    // or to be retried: a plan and an evaluation are no code modification. Its time is the phase's own, from when the
    // phase began or last became active.
    let stage = match phase {
        RunPhase::Planning => Stage::Plan,
        RunPhase::Building => Stage::Change,
        RunPhase::Evaluating => Stage::Evaluation,
    };
    let (activity, reason) = match run.status {
        RunStatus::Queued => ("작업자 대기", Some(run.stage.clone())),
        RunStatus::AwaitingUser => ("사용자 확인 대기", reason),
        _ => (stage.label(), reason),
    };
    let since = active_since(run);
    let since = js::max(run.phase_since.unwrap_or(since), since);
    Placement { reason, ..Placement::new(stage, run_state(run), since, in_round(activity)) }
}
