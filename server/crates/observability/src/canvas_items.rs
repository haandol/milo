//! The items of the canvas: every request, pull request and other piece of factory work at its current stage.

use std::collections::{HashMap, HashSet};

use base::Result;
use cstore::{
    CiCheckStatus, Pull, PullTierJudgment, PullTierJudgmentStatus, PullTierLabel, RemotePullState, Run, RunKind,
    RunStatus, RuntimeExecution, RuntimeExecutionState, WorkRequest, WorkRequestOrigin, WorkRequestState,
};
use ctx::Ctx;
use domain::IN_FLIGHT_STATUSES;
use js::prefix_utf16;
use jsjson::{Object, Value, format_number, obj};
use platform::Context;
use requests::{ProjectWork, replaced_revisions};
use rules::approval;
use rules::pull_display::{HeadRecord, ci_repair, landing, person_merge};
use tickets::{needs_ticket_review, ticket_review_of};

use crate::canvas::{Placement, Stage, State, active_since, kind_title, place, run_state};
use crate::counts::awaits_reviews;

/// How long a merged pull request stays on the canvas.
const MERGED_SHOWN_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

/// What a ticket request shows until its content has a verdict.
const AWAITS_TICKET_REVIEW: &str = "티켓 리뷰 대기";

/// A project's work with what places it on the canvas.
pub(crate) struct Canvas<'a> {
    context: &'a Context,
    now: f64,
    /// Every run, benchmark replays included.
    all_runs: Vec<&'a Run>,
    /// The runs without the benchmark replays, which are no request's work.
    runs: Vec<&'a Run>,
    requests: Vec<&'a WorkRequest>,
    pulls: Vec<&'a Pull>,
    work: ProjectWork<'a>,
    /// The latest running execution of each run.
    executions: HashMap<&'a str, &'a RuntimeExecution>,
    /// The runs that published a pull request.
    published: HashSet<&'a str>,
    /// The requests a newer revision replaced, which only that revision shows. An edit recorded while Milo's review label
    /// gates its ticket is no work, and replaces nothing until it is applied.
    superseded: HashSet<&'a str>,
}

impl<'a> Canvas<'a> {
    pub fn new(
        context: &'a Context,
        now: f64,
        runs: impl IntoIterator<Item = &'a Run>,
        requests: impl IntoIterator<Item = &'a WorkRequest>,
        pulls: impl IntoIterator<Item = &'a Pull>,
        executions: impl IntoIterator<Item = &'a RuntimeExecution>,
    ) -> Canvas<'a> {
        let all_runs: Vec<&Run> = runs.into_iter().collect();
        let requests: Vec<&WorkRequest> = requests.into_iter().collect();
        let pulls: Vec<&Pull> = pulls.into_iter().collect();
        Canvas {
            context,
            now,
            runs: all_runs.iter().copied().filter(|run| run.benchmark.is_none()).collect(),
            work: ProjectWork::new(requests.iter().copied(), all_runs.iter().copied(), pulls.iter().copied()),
            executions: running_executions(executions),
            published: pulls.iter().map(|pull| pull.run_id.as_str()).collect(),
            superseded: replaced_revisions(requests.iter().copied()),
            all_runs,
            requests,
            pulls,
        }
    }

    /// The items: requests, then pull requests, then the work of no request.
    pub async fn items(&self, ctx: &Ctx) -> Result<Vec<Object>> {
        let mut items = Vec::new();
        for request in self.requests.iter().filter(|request| self.is_shown(request)) {
            items.extend(self.request_item(ctx, request).await?);
        }
        items.extend(self.pulls.iter().filter_map(|pull| self.pull_item(pull)));
        items.extend(self.all_runs.iter().filter(|run| self.is_factory_work(run)).map(|run| self.run_item(run)));
        Ok(items)
    }

    fn is_shown(&self, request: &WorkRequest) -> bool {
        let ended = matches!(
            request.state,
            WorkRequestState::Cancelled | WorkRequestState::NoChange | WorkRequestState::Done
        );
        !ended && !self.superseded.contains(request.id.as_str()) && request.unapplied != Some(true)
    }

    /// The request's item; None once its pull request shows it.
    async fn request_item(&self, ctx: &Ctx, request: &WorkRequest) -> Result<Option<Object>> {
        let base = obj! {
            "key" => format!("request:{}", request.id),
            "label" => short_id(&request.id),
            "title" => &request.title,
        };
        if request.state == WorkRequestState::Split {
            let item = self.place_split(request).of(base);
            return Ok(Some(
                item.with("requestId", &request.id).with("runId", Value::Null).with("pullId", Value::Null),
            ));
        }
        let base = base.with("requestId", &request.id).with("pullId", Value::Null);
        let own = self.runs_of(request);
        // Pull request tasks belong to the pull request's item; factory reviews are no request's work.
        let is_work = |run: &&&Run| run.kind != RunKind::Review && run.pull_task.is_none() && is_open(run.status);
        let active = own.iter().find(is_work).copied();
        let ticket = self.ticket(ctx, request, active).await?;
        if let Some(run) = active {
            let mut placement = self.place(run);
            if ticket == Ticket::Unreviewed {
                placement.activity = AWAITS_TICKET_REVIEW.to_owned();
            }
            return Ok(Some(placement.of(base).with("runId", &run.id)));
        }
        let change = own.iter().find(|run| run.kind == RunKind::Change).copied();
        if change.is_some_and(|run| self.published.contains(run.id.as_str())) {
            return Ok(None);
        }
        let (placement, run) = self.place_waiting(request, ticket, change);
        Ok(Some(placement.of(base).with("runId", Value::or_null(run.map(|run| &run.id)))))
    }

    /// The runs of the request, the last updated first.
    fn runs_of(&self, request: &WorkRequest) -> Vec<&'a Run> {
        latest_first(self.runs.iter().copied().filter(|run| run.request_id.as_ref() == Some(&request.id)))
    }

    /// Whether the request is a ticket's and its content waits for its review. It does until it has a verdict, also while
    /// its analysis, which is that review, runs. The review is read only where that wait is shown.
    async fn ticket(&self, ctx: &Ctx, request: &WorkRequest, active: Option<&Run>) -> Result<Ticket> {
        if !needs_ticket_review(self.context, request) {
            return Ok(Ticket::None);
        }
        let shows_wait = match active {
            Some(run) => run.kind == RunKind::Analysis,
            None => request.state == WorkRequestState::Received,
        };
        let is_unreviewed = shows_wait && ticket_review_of(ctx, self.context, request).await?.is_none();
        Ok(if is_unreviewed { Ticket::Unreviewed } else { Ticket::Reviewed })
    }

    /// Where a split request is: it shows its progress, and its subtasks, each counted by its latest revision, carry the
    /// work.
    fn place_split(&self, request: &WorkRequest) -> Placement {
        let is_subtask = |child: &&&WorkRequest| {
            child.parent_id.get() == Some(&request.id)
                && child.origin.get() == Some(&WorkRequestOrigin::Subtask)
                && !self.superseded.contains(child.id.as_str())
        };
        let subtasks: Vec<&&WorkRequest> = self.requests.iter().filter(is_subtask).collect();
        let finished = subtasks.iter().filter(|subtask| self.work.is_finished(subtask)).count();
        let activity = format!("하위 작업 {finished}/{} 끝남", subtasks.len());
        Placement::new(Stage::Analysis, State::Active, request.updated_at, activity)
    }

    /// Where a request without a run under way is, with the run that shows it when one does.
    fn place_waiting(
        &self,
        request: &WorkRequest,
        ticket: Ticket,
        change: Option<&'a Run>,
    ) -> (Placement, Option<&'a Run>) {
        let queued = |stage, since, activity: &str| Placement::new(stage, State::Queued, since, activity);
        let waits = |stage, activity: &str| {
            Placement::new(stage, State::WaitingHuman, request.updated_at, activity).because(request.state.as_str())
        };
        let placement = match (request.state, change) {
            (WorkRequestState::Received, _) => {
                let activity = if ticket == Ticket::Unreviewed { AWAITS_TICKET_REVIEW } else { "분석 대기" };
                queued(Stage::Intake, request.created_at, activity)
            }
            (WorkRequestState::Analyzing, _) => queued(Stage::Analysis, request.updated_at, "분석 대기"),
            // A ticket's requester completes the ticket itself.
            (WorkRequestState::NeedsClarification, _) if ticket != Ticket::None => {
                waits(Stage::Analysis, "티켓 보완 대기")
            }
            (WorkRequestState::NeedsClarification, _) => waits(Stage::Analysis, "추가 확인 답변 대기"),
            (WorkRequestState::NeedsDecision, _) => waits(Stage::Decision, "ADR 결정 확인 대기"),
            (_, None) => self.place_ready(request),
            (_, Some(run)) if run.status == RunStatus::Completed => {
                return (queued(Stage::Delivery, run.updated_at, "PR 전달 대기"), Some(run));
            }
            (_, Some(run)) => {
                let stopped = Placement::new(Stage::Change, State::Stopped, run.updated_at, "실행 중단");
                return (stopped.because(run.reason.as_deref().unwrap_or(run.status.as_str())), Some(run));
            }
        };
        (placement, None)
    }

    /// Where a request is whose code work may start once the subtasks it depends on ended.
    fn place_ready(&self, request: &WorkRequest) -> Placement {
        let pending = self.work.unfinished_dependencies(request);
        let (state, activity) = if pending.iter().any(|pending| pending.state == WorkRequestState::Cancelled) {
            // A cancelled dependency never merges, so a person decides rather than other work.
            (State::WaitingHuman, "선행 하위 작업이 취소되어 담당자 확인 대기")
        } else if !pending.is_empty() {
            (State::Queued, "선행 하위 작업 대기")
        } else {
            (State::Queued, "코드 수정 대기")
        };
        Placement::new(Stage::Change, state, request.updated_at, activity)
    }

    /// The pull request's item; None once it is closed, or was merged more than a day ago.
    fn pull_item(&self, pull: &Pull) -> Option<Object> {
        let (placement, task) = match pull.remote.state {
            RemotePullState::Closed => return None,
            RemotePullState::Merged if self.now - pull.updated_at > MERGED_SHOWN_MS => return None,
            RemotePullState::Merged => {
                let activity = person_merge(pull).unwrap_or_else(|| "병합 완료".to_owned());
                (Placement::new(Stage::Merged, State::Done, pull.updated_at, activity), None)
            }
            RemotePullState::Open => self.place_pull(pull),
        };
        let run = self.runs.iter().find(|run| run.id == pull.run_id);
        Some(placement.of(obj! {
            "key" => format!("pull:{}", pull.id),
            "label" => format!("PR {}", pull.remote.remote_id),
            "title" => &pull.remote.title,
            "requestId" => Value::or_null(run.and_then(|run| run.request_id.as_ref())),
            "runId" => task.map_or(&pull.run_id, |task| &task.id),
            "pullId" => &pull.id,
        }))
    }

    /// Where an open pull request is, with the task that works on it when one places it.
    fn place_pull(&self, pull: &Pull) -> (Placement, Option<&'a Run>) {
        let is_task = |run: &&&Run| {
            run.pull_task.as_ref().is_some_and(|task| task.pull_id == pull.id)
                && IN_FLIGHT_STATUSES.contains(&run.status)
        };
        let task = self.runs.iter().find(is_task).copied();
        let task_at = |run, stage, activity: &str| {
            (Placement::new(stage, run_state(run), active_since(run), activity), Some(run))
        };
        // A repair and an integration are Milo's turn, whatever the pull request says of its head.
        match task {
            Some(run) if run.kind == RunKind::PullLand => {
                return task_at(run, Stage::Change, "대상 브랜치 통합 충돌 해결");
            }
            Some(run) if run.kind == RunKind::PullRepair => {
                return task_at(run, Stage::Change, "필수 CI 실패 수정");
            }
            _ => {}
        }
        if let Some(repair) = ci_repair(pull) {
            let activity = match failing_checks(pull) {
                checks if checks.is_empty() => repair.reason.to_owned(),
                checks => format!("{} ({})", repair.reason, checks.join(", ")),
            };
            return (place_left_to_people(pull, repair, activity, "ci_failed"), None);
        }
        if let Some(landing) = landing(pull) {
            return (place_left_to_people(pull, landing, landing.reason.to_owned(), "integration_needed"), None);
        }
        match (task, pull.tier_judgment.get()) {
            (Some(run), _) if run.kind == RunKind::PullCheck => task_at(run, Stage::Checks, "새 head 재검사"),
            (Some(run), _) => task_at(run, Stage::Tier, "4관점 리뷰"),
            _ if pull.remote.draft => {
                let activity = "초안 PR · 사람 확인 필요";
                (Placement::new(Stage::Delivery, State::WaitingHuman, pull.updated_at, activity), None)
            }
            (None, None) => {
                (Placement::new(Stage::Tier, State::Queued, pull.updated_at, "리뷰 등급 판정 대기"), None)
            }
            (None, Some(judgment)) => (place_judged(pull, judgment), None),
        }
    }

    /// Work of no request that is under way and has no pull request yet: baseline and ontology preparation, pattern
    /// reviews, improvement batches and their comparison replays.
    fn is_factory_work(&self, run: &Run) -> bool {
        run.request_id.as_deref().unwrap_or_default().is_empty()
            && is_open(run.status)
            && !self.published.contains(run.id.as_str())
    }

    fn run_item(&self, run: &Run) -> Object {
        let base =
            obj! { "key" => format!("run:{}", run.id), "label" => short_id(&run.id), "title" => work_title(run) };
        self.place(run).of(base).with("requestId", Value::Null).with("runId", &run.id).with("pullId", Value::Null)
    }

    fn place(&self, run: &Run) -> Placement {
        place(run, self.executions.get(run.id.as_str()).copied())
    }
}

/// What the ticket a request came from means for its item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ticket {
    /// The request came from no ticket that is reviewed.
    None,
    Unreviewed,
    /// Its content has a verdict, or the item does not show whether it has.
    Reviewed,
}

/// The runs, the last updated first; runs updated together keep their order.
pub(crate) fn latest_first<'a>(runs: impl IntoIterator<Item = &'a Run>) -> Vec<&'a Run> {
    let mut runs: Vec<&Run> = runs.into_iter().collect();
    runs.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
    runs
}

fn running_executions<'a>(
    executions: impl IntoIterator<Item = &'a RuntimeExecution>,
) -> HashMap<&'a str, &'a RuntimeExecution> {
    let mut latest: HashMap<&str, &RuntimeExecution> = HashMap::new();
    let running =
        |execution: &&RuntimeExecution| execution.state == RuntimeExecutionState::Running && !execution.terminated;
    for execution in executions.into_iter().filter(running) {
        let Some(run_id) = execution.run_id.as_deref() else { continue };
        let known = latest.entry(run_id).or_insert(execution);
        if known.created_at < execution.created_at {
            *known = execution;
        }
    }
    latest
}

/// Whether a run of the status keeps its work on the canvas: in flight or awaiting its user.
fn is_open(status: RunStatus) -> bool {
    IN_FLIGHT_STATUSES.contains(&status) || status == RunStatus::AwaitingUser
}

fn short_id(id: &str) -> String {
    format!("#{}", prefix_utf16(id, 6).well_formed())
}

/// The title of work that belongs to no request.
fn work_title(run: &Run) -> &'static str {
    if run.benchmark.is_some() {
        "개선 비교 재실행"
    } else if run.improvement.is_some() {
        "팩토리 개선 요청"
    } else if run.kind == RunKind::Review {
        "패턴 리뷰"
    } else {
        kind_title(run)
    }
}

/// The names of the failed checks of the pull request's head, each once.
fn failing_checks(pull: &Pull) -> Vec<&str> {
    let mut failing: Vec<&str> = Vec::new();
    let failed = |status| status == CiCheckStatus::Failed;
    for check in
        pull.remote.checks.iter().filter(|check| check.head_sha == pull.remote.head_sha && failed(check.status))
    {
        if !failing.contains(&check.name.as_str()) {
            failing.push(&check.name);
        }
    }
    failing
}

/// Where a pull request is whose head Milo left to people. While Milo reads its own commit back, that is Milo's check of
/// its result rather than a person's turn.
fn place_left_to_people(pull: &Pull, record: HeadRecord<'_>, activity: String, reason: &str) -> Placement {
    let (state, reason) =
        if record.reading_back() { (State::Active, "outcome_unknown") } else { (State::WaitingHuman, reason) };
    Placement::new(Stage::Approval, state, pull.updated_at, activity).because(reason)
}

/// Where a pull request with a review tier waits for its merge.
fn place_judged(pull: &Pull, judgment: &PullTierJudgment) -> Placement {
    let remote = &pull.remote;
    let is_stopped = judgment.status == PullTierJudgmentStatus::Stopped;
    if judgment.tier == PullTierLabel::Low && !is_stopped {
        let (state, activity) = if remote.merge_queued {
            (State::Active, "병합 대기열")
        } else {
            (State::Queued, "low · 바로 병합 조건 확인")
        };
        return Placement::new(Stage::Fastlane, state, judgment.at, activity).because(pull.merge_state.as_str());
    }
    let counted = pull.approvals.get().filter(|approvals| approvals.head_sha == remote.head_sha);
    let approved = counted.map_or(0, |approvals| approvals.approvers.len());
    let required = approval::required(judgment.required_approvals, remote);
    let activity = format!("{} · 승인 {approved}/{}", judgment.tier, format_number(required));
    let state = if is_stopped || awaits_reviews(pull) { State::WaitingHuman } else { State::Active };
    let reason = if is_stopped { "stopped" } else { pull.merge_state.as_str() };
    Placement::new(Stage::Approval, state, judgment.at, activity).because(reason)
}
