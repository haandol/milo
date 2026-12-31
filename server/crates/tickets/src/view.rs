//! What a ticket shows of its logical request: Milo's one status comment, the stage the ticket moves to and the marks of
//! its review.

use std::collections::HashSet;

use cstore::{
    Pull, PullMergeState, RemotePullState, Run, RunKind, RunPhase, RunPlanReview, RunStatus, TicketReview,
    TicketReviewBasis, TicketTicketReviewStatus, WorkRequest, WorkRequestHoldReason, WorkRequestState,
};
use jsjson::{JsString, format_number};
use workscope::ticket::{QUESTIONS_MAX, Shown, review_lines, review_text, section};

use crate::reviews::labelled_pass;
use crate::snapshots::newest;

/// A stage Milo moves a ticket to.
pub use cstore::TicketStatusRecordStage as Stage;

/// The identity line of the one Milo status comment; a lost comment id is found again by it.
pub const TICKET_MARKER: &str = "Milo 상태 코멘트 · 자동 갱신";

/// What the comment says of an edit Milo recorded but does not use while its ticket review label is on.
pub const UNAPPLIED_EDIT_NOTICE: &str =
    "- 리뷰 뒤 바뀐 내용은 작업에 반영되지 않았습니다. 리뷰됨 라벨을 떼면 다시 리뷰합니다.";

/// Why a request waits while the project's baseline awaits an administrator's adoption.
pub const AWAITING_BASELINE_NOTICE: &str = "- 대기 이유: 관리자가 현재 버전의 기준선을 채택해야 합니다. 채택 전에는 분석·ADR 결정 확인·코드 수정·병합이 진행되지 않습니다.";

/// Why a ticket request waits whose review needs a business model: the ontology is on without a model adopted for the
/// baseline, and only the project's owners can change that.
pub const AWAITING_MODEL_NOTICE: &str = "- 대기 이유: 온톨로지가 켜져 있지만 현재 기준선에 채택한 업무 모델이 없습니다. 관리자나 지정한 업무 전문가가 Milo에서 업무 모델을 만들어 채택하거나, 관리자가 온톨로지를 끄면 티켓을 고치지 않아도 리뷰가 시작됩니다.";

/// The review marks a ticket shows for its latest revision's verdict.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewedReview {
    /// The digest of the reviewed content.
    pub digest: String,
    pub status: TicketTicketReviewStatus,
    /// The ticket review section for the ticket's body.
    pub section: JsString,
    /// Whether Milo confirmed its label for this very pass.
    pub label_confirmed: bool,
}

/// What a ticket shows of a logical request.
#[derive(Clone, Debug, PartialEq)]
pub struct TicketView {
    /// The stage to move the ticket to; None leaves it where it is.
    pub stage: Option<Stage>,
    /// The lines of the comment.
    pub lines: Vec<JsString>,
    /// None while the content has no verdict, for a verdict recovered from the ticket's own section, which the ticket
    /// shows already, and for a request whose ticket has no review.
    pub ticket_review: Option<ViewedReview>,
}

/// A ticket request's review as its ticket shows it.
#[derive(Clone, Debug, Default)]
pub struct TicketReviewState<'a> {
    /// Whether the request is a ticket request; the rest says nothing otherwise.
    pub needed: bool,
    /// The record of the content's review.
    pub review: Option<&'a TicketReview>,
    /// The seal its section carries (see [`ticket_review_seal`](crate::ticket_review_seal)).
    pub seal: Option<&'a str>,
    /// The machine-readable record its section carries.
    pub payload: Option<&'a str>,
    /// Whether the request ended without a verdict: its analysis failed and is not tried again.
    pub failed: bool,
    /// Whether Milo confirmed its label for the pass, so that the label gates the ticket (see [`labelled_pass`]).
    pub labelled: bool,
    /// Whether an edit since the review was recorded but is no work input while the label is on.
    pub unapplied: bool,
    /// What a later analysis of the passed content asks the requester once it needs clarification, without the project's
    /// secrets.
    pub questions: Vec<String>,
    /// Whether the review waits for the project's business model (see [`awaits_model`](crate::awaits_model)).
    pub awaits_model: bool,
}

/// The progress of a split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Children {
    /// How many of the subtasks finished.
    pub finished: usize,
    pub total: usize,
}

/// Whether the run holds or waits for its turn: queued, running or waiting for something.
pub(crate) fn is_active(run: &Run) -> bool {
    matches!(
        run.status,
        RunStatus::Queued | RunStatus::Running | RunStatus::AwaitingExternal | RunStatus::AwaitingUser
    )
}

/// The request created last, the first given of several created at once.
pub(crate) fn latest_request<'a>(requests: impl IntoIterator<Item = &'a WorkRequest>) -> Option<&'a WorkRequest> {
    newest(requests, |request| request.created_at)
}

/// Where a logical request stands: what its lines say first.
struct Standing {
    /// The stage the ticket moves to.
    stage: Option<Stage>,
    lines: Vec<JsString>,
    /// Whether the request's next step needs the project's current baseline.
    needs_baseline: bool,
}

impl Standing {
    fn new(stage: Option<Stage>, line: impl Into<JsString>) -> Standing {
        Standing { stage, lines: vec![line.into()], needs_baseline: false }
    }

    fn with(mut self, lines: impl IntoIterator<Item = JsString>) -> Standing {
        self.lines.extend(lines);
        self
    }

    fn on_baseline(self) -> Standing {
        Standing { needs_baseline: true, ..self }
    }
}

/// A logical request with its work, as its view reads it.
struct Subject<'a> {
    requests: &'a [&'a WorkRequest],
    /// The latest revision.
    request: &'a WorkRequest,
    /// The runs of the revisions' own work, the latest changed first.
    runs: Vec<&'a Run>,
    /// The latest revision's own pull request, else one an earlier revision left open: a pull request that ended before
    /// this revision belongs to the earlier cycle.
    pull: Option<&'a Pull>,
    /// Whether the pull request is the latest revision's own.
    is_own_pull: bool,
    children: Option<Children>,
    state: &'a TicketReviewState<'a>,
    /// The verdict of the ticket's review.
    verdict: Option<&'a TicketReview>,
}

/// What the ticket shows of a logical request, given its revisions, the project's runs and pull requests and its split's
/// progress. None when there is nothing to show: no request, or a received one that is no ticket request and has no work
/// yet.
///
/// Only fixed texts of Milo's, the provider's pull request links, tiers, counts and the review's items, scenarios and
/// questions (redacted, bounded model output) appear; never the request's text, other model output, reasoning or errors.
///
/// - A held request has no stage, also with an open or merged pull request, so Milo never moves a ticket a person moved
///   out of the work states; its comment shows the hold.
/// - A ticket request shows where its review stands: waiting while its content has no verdict, failed when it ended
///   without one, and the verdict once there is one. A pass moves the ticket to `ticketReviewed` until its code work
///   starts, and a failure moves it nowhere. While the content is reviewed again because a person took Milo's label off,
///   the ticket moves nowhere and shows that its work waits, its pull request with it.
/// - An edit Milo recorded but does not use while its label is on is said to be so, with how to have it reviewed.
/// - While the project's baseline `awaits_adoption` (see [`baseline_awaits_adoption`](crate::baseline_awaits_adoption)), a
///   request whose analysis, decision, code work or merge waits on it says so, and a ticket whose review waits for the
///   project's business model says what its owners must do.
pub fn view_ticket(
    requests: &[&WorkRequest],
    runs: &[&Run],
    pulls: &[&Pull],
    children: Option<Children>,
    state: &TicketReviewState<'_>,
    awaits_adoption: bool,
) -> Option<TicketView> {
    let subject = Subject::new(requests, runs, pulls, children, state)?;
    let Standing { mut stage, mut lines, needs_baseline } = subject.standing()?;
    let is_passed = subject.is_passed();
    // A passed ticket shows as reviewed until its code work starts.
    let is_changing = subject.runs.iter().any(|run| run.kind == RunKind::Change);
    if stage == Some(Stage::Started) && is_passed && !is_changing {
        stage = Some(Stage::TicketReviewed);
    }
    if awaits_adoption && needs_baseline {
        lines.push(AWAITING_BASELINE_NOTICE.into());
    }
    if state.unapplied && is_passed {
        lines.push(UNAPPLIED_EDIT_NOTICE.into());
    }
    let shows_split = matches!(subject.request.state, WorkRequestState::Split | WorkRequestState::Done);
    if let Some(Children { finished, total }) = children.filter(|children| children.total > 0 && !shows_split) {
        lines.push(format!("- 하위 작업: {finished}/{total} 끝남").into());
    }
    let mut ticket_review = None;
    if let Some(verdict) = subject.verdict {
        let shown = Shown::from(verdict);
        lines.extend(["".into(), "**티켓 리뷰**".into()]);
        lines.extend(review_lines(&shown));
        // A verdict recovered from the ticket's own section is what the ticket shows already.
        let seal = state.seal.filter(|seal| !seal.is_empty() && verdict.basis != TicketReviewBasis::Ticket);
        ticket_review = seal.map(|seal| ViewedReview {
            digest: verdict.digest.clone(),
            status: verdict.status,
            section: section(&shown, seal, state.payload),
            label_confirmed: labelled_pass(Some(verdict)),
        });
    }
    Some(TicketView { stage, lines, ticket_review })
}

/// The status comment Milo keeps on the ticket for the view, its marker last.
pub fn ticket_body(view: &TicketView) -> JsString {
    let mut body = JsString::from("**Milo 진행 상황**");
    for line in &view.lines {
        body.push_str("\n");
        body.push_str(line);
    }
    body.push_str("\n\n");
    body.push_str(TICKET_MARKER);
    body
}

impl<'a> Subject<'a> {
    fn new(
        requests: &'a [&'a WorkRequest],
        runs: &[&'a Run],
        pulls: &[&'a Pull],
        children: Option<Children>,
        state: &'a TicketReviewState<'a>,
    ) -> Option<Subject<'a>> {
        let request = latest_request(requests.iter().copied())?;
        let is_own_work = |run: &&Run| {
            let is_theirs = |id: &String| requests.iter().any(|request| request.id == *id);
            run.request_id.as_ref().is_some_and(is_theirs) && run.benchmark.is_none() && run.pull_task.is_none()
        };
        let mut runs: Vec<&Run> = runs.iter().copied().filter(is_own_work).collect();
        runs.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at));
        let latest_runs: HashSet<&str> = runs
            .iter()
            .filter(|run| run.request_id.as_ref() == Some(&request.id))
            .map(|run| run.id.as_str())
            .collect();
        let latest_pull = |keep: &dyn Fn(&Pull) -> bool| {
            newest(pulls.iter().copied().filter(|pull| keep(pull)), |pull| pull.updated_at)
        };
        let own_pull = latest_pull(&|pull| latest_runs.contains(pull.run_id.as_str()));
        let pull = own_pull.or_else(|| {
            latest_pull(&|pull| {
                runs.iter().any(|run| run.id == pull.run_id)
                    && (pull.remote.state == RemotePullState::Open || pull.updated_at >= request.created_at)
            })
        });
        let verdict = state.review.filter(|_| state.needed);
        Some(Subject { requests, request, runs, pull, is_own_pull: own_pull.is_some(), children, state, verdict })
    }

    fn is_passed(&self) -> bool {
        self.verdict.is_some_and(|verdict| verdict.status == TicketTicketReviewStatus::Passed)
    }

    fn is_failed(&self) -> bool {
        self.verdict.is_some_and(|verdict| verdict.status == TicketTicketReviewStatus::Failed)
    }

    /// Whether a person took Milo's confirmed label off: the earlier revisions wait while the current content is reviewed.
    fn is_reviewed_again(&self) -> bool {
        self.state.needed
            && self.requests.iter().any(|request| {
                request.state != WorkRequestState::Cancelled
                    && request.hold.get().is_some_and(|hold| hold.reason == WorkRequestHoldReason::Review)
            })
    }

    /// The latest changed run of the kind that is work of the latest revision.
    fn own_run(&self, keep: impl Fn(&Run) -> bool) -> Option<&'a Run> {
        let is_latest = |run: &Run| run.request_id.as_ref() == Some(&self.request.id);
        self.runs.iter().copied().find(|run| is_latest(run) && keep(run))
    }

    fn pull_lines(&self) -> Vec<JsString> {
        self.pull.map(pull_lines).unwrap_or_default()
    }

    /// Where the request stands. None when it has nothing to show yet.
    fn standing(&self) -> Option<Standing> {
        let state = self.request.state;
        let pull = self.pull.map(|pull| pull.remote.state);
        let is_open = pull == Some(RemotePullState::Open);
        let is_cancelled = state == WorkRequestState::Cancelled;
        if self.request.hold.is_value() && !is_cancelled {
            return Some(self.held(is_open));
        }
        if self.is_reviewed_again() && !is_cancelled {
            return Some(self.reviewed_again(is_open));
        }
        if pull == Some(RemotePullState::Merged) {
            return Some(Standing::new(Some(Stage::Done), "- 단계: 병합 완료").with(self.pull_lines()));
        }
        if is_open && state == WorkRequestState::NoChange && !self.is_own_pull {
            // The latest content needs no change: the pull request an earlier revision opened is left to people.
            let standing = Standing::new(None, "- 단계: 코드 변경이 필요 없다고 판단했습니다.");
            let notice = "- 이전 작업의 PR은 사람에게 남깁니다. Milo는 이 PR을 병합·통합하거나 고치지 않습니다.";
            return Some(standing.with(self.pull_lines()).with([notice.into()]));
        }
        if is_open {
            let is_draft = self.pull.is_some_and(|pull| pull.remote.draft);
            let line =
                if is_draft { "- 단계: 초안 PR · 사람 확인 필요" } else { "- 단계: PR 리뷰 중" };
            return Some(Standing::new(Some(Stage::Review), line).with(self.pull_lines()).on_baseline());
        }
        match state {
            WorkRequestState::Cancelled => Some(Standing::new(None, "- 단계: 요청이 취소되었습니다.")),
            WorkRequestState::NoChange => {
                Some(Standing::new(None, "- 단계: 코드 변경이 필요 없다고 판단했습니다."))
            }
            WorkRequestState::Done => {
                Some(Standing::new(Some(Stage::Done), "- 단계: 모든 하위 작업이 끝났습니다."))
            }
            WorkRequestState::Split => {
                let Children { finished, total } = self.children.unwrap_or(Children { finished: 0, total: 0 });
                let line = format!("- 단계: 하위 작업 진행 중 ({finished}/{total} 끝남)");
                Some(Standing::new(Some(Stage::Started), line))
            }
            WorkRequestState::NeedsClarification => Some(self.needs_clarification()),
            WorkRequestState::NeedsDecision => Some(self.needs_decision().on_baseline()),
            WorkRequestState::Received | WorkRequestState::Analyzing | WorkRequestState::Ready => {
                self.working().map(Standing::on_baseline)
            }
        }
    }

    /// A person moved the ticket out of the work states, or it is gone: Milo moves it nowhere while the hold lasts,
    /// whatever its pull request shows, and the stage it reached is written once the ticket is back.
    fn held(&self, is_open: bool) -> Standing {
        let line = "- 단계: 티켓이 작업 상태 밖에 있어 보류 중입니다. 돌아오면 이어서 진행합니다.";
        let notice = "- 보류 중에는 Milo가 PR을 병합·통합하거나 CI를 다시 실행·수정하지 않습니다. 사람은 직접 병합할 수 있습니다.";
        Standing::new(None, line).with(self.pull_lines()).with(is_open.then(|| notice.into()))
    }

    fn reviewed_again(&self, is_open: bool) -> Standing {
        let is_analysed = self.own_run(is_active).is_some_and(|run| run.kind == RunKind::Analysis);
        let line = if self.is_failed() {
            "- 단계: 티켓 리뷰 · 보완 필요. 티켓 본문을 고치면 다시 리뷰합니다."
        } else if is_analysed {
            "- 단계: 리뷰됨 라벨이 떼어져 티켓을 다시 리뷰하는 중입니다."
        } else {
            "- 단계: 리뷰됨 라벨이 떼어져 작업을 멈추고 티켓을 다시 리뷰합니다."
        };
        let notice = "- 다시 리뷰가 통과할 때까지 Milo는 이 PR에 게시하거나 병합·통합하지 않습니다. 사람은 직접 병합할 수 있습니다.";
        Standing::new(None, line).with(self.pull_lines()).with(is_open.then(|| notice.into()))
    }

    /// A ticket request is answered only by editing the ticket.
    fn needs_clarification(&self) -> Standing {
        if !self.state.needed {
            return Standing::new(Some(Stage::Started), "- 단계: 추가 확인 답변을 기다립니다.");
        }
        if !self.is_passed() {
            let line = "- 단계: 티켓 리뷰 · 보완 필요. 티켓 본문을 고치면 다시 리뷰합니다.";
            return Standing::new(None, line);
        }
        // A later analysis of the passed content asks: its questions are the ticket's review questions, and the passed
        // review stays as it is. While Milo's label is on, an edit is reviewed only once it is taken off.
        let line = if self.state.labelled {
            "- 단계: 추가 확인이 필요합니다. 티켓 본문을 고친 뒤 리뷰됨 라벨을 떼면 다시 리뷰합니다."
        } else {
            "- 단계: 추가 확인이 필요합니다. 티켓 본문을 고치면 다시 리뷰합니다."
        };
        Standing::new(Some(Stage::Started), line).with(bounded_lines("질문", &self.state.questions))
    }

    fn needs_decision(&self) -> Standing {
        let change = self.own_run(|run| run.kind == RunKind::Change);
        let Some(review) = change.and_then(disputed_scenarios) else {
            return Standing::new(Some(Stage::Started), "- 단계: ADR 결정 확인을 기다립니다.");
        };
        // Only the ticket changes a scenario, so its requester is told why it was returned and what to do.
        let line = if self.state.labelled {
            "- 단계: 계획 단계에서 티켓의 시나리오를 실행할 수 없다고 판단했습니다. 티켓 본문을 고친 뒤 리뷰됨 라벨을 떼면 다시 리뷰합니다."
        } else {
            "- 단계: 계획 단계에서 티켓의 시나리오를 실행할 수 없다고 판단했습니다. 티켓 본문을 고치면 다시 리뷰합니다."
        };
        let reasons: Vec<&String> = review.problems.iter().map(|problem| &problem.reason).collect();
        Standing::new(Some(Stage::Started), line).with(bounded_lines("이유", &reasons))
    }

    /// The request's own work, or what it waits for before it starts.
    fn working(&self) -> Option<Standing> {
        let started = |line: &str| Some(Standing::new(Some(Stage::Started), line));
        let active = self.runs.iter().copied().find(|run| is_active(run));
        if let Some(run) = active.filter(|run| run.kind == RunKind::Change) {
            if run.status == RunStatus::AwaitingUser {
                return started("- 단계: 코드 수정 · 사용자 확인 대기");
            }
            return started(&format!("- 단계: 코드 수정 중 ({}회차)", run.attempts.len() + 1));
        }
        if self.state.needed && self.verdict.is_none() {
            return Some(self.awaiting_review(active));
        }
        if let Some(run) = active {
            return started(match run.kind {
                RunKind::Baseline => "- 단계: 기준선 준비 중",
                RunKind::Ontology => "- 단계: 업무 모델 준비 중",
                RunKind::Analysis => "- 단계: 요청 분석 중",
                RunKind::Decision => "- 단계: ADR 결정 초안 작성 중",
                _ => "- 단계: 작업 중",
            });
        }
        let change = self.runs.iter().find(|run| run.kind == RunKind::Change);
        let is_stopped =
            |run: &&Run| matches!(run.status, RunStatus::Failed | RunStatus::Cancelled | RunStatus::Unknown);
        if change.is_some_and(is_stopped) {
            return started("- 단계: 실행이 중단되었습니다. 재개가 필요합니다.");
        }
        match self.request.state {
            WorkRequestState::Received if !self.state.needed => None,
            WorkRequestState::Ready => started("- 단계: 코드 수정 대기"),
            _ => started("- 단계: 요청 분석 대기"),
        }
    }

    /// Until its content has a verdict the ticket waits for its review, which its analysis is.
    fn awaiting_review(&self, active: Option<&Run>) -> Standing {
        if active.is_some_and(|run| run.kind == RunKind::Analysis) {
            return Standing::new(None, "- 단계: 티켓 리뷰 대기 · 리뷰 진행 중");
        }
        if self.state.failed {
            return Standing::new(None, "- 단계: 티켓 리뷰 실패. 리뷰를 더 시도하지 않습니다.");
        }
        let notice = self.state.awaits_model.then(|| AWAITING_MODEL_NOTICE.into());
        Standing::new(None, "- 단계: 티켓 리뷰 대기").with(notice)
    }
}

/// The scenario problems a change waits on because its planning reported them.
fn disputed_scenarios(run: &Run) -> Option<&RunPlanReview> {
    let is_planning = run.status == RunStatus::AwaitingUser && run.phase == Some(RunPhase::Planning);
    run.plan_review.get().filter(|review| is_planning && !review.problems.is_empty())
}

/// The texts as one line each under the label, those beyond ten counted.
fn bounded_lines(label: &str, texts: &[impl AsRef<str>]) -> Vec<JsString> {
    let line = |text: &str| {
        let mut line = JsString::from(format!("- {label}: "));
        line.push_str(review_text(text));
        line
    };
    let mut lines: Vec<JsString> = texts.iter().take(QUESTIONS_MAX).map(|text| line(text.as_ref())).collect();
    if texts.len() > QUESTIONS_MAX {
        lines.push(format!("- 나머지 {label} {}개는 생략했습니다.", texts.len() - QUESTIONS_MAX).into());
    }
    lines
}

fn pull_lines(pull: &Pull) -> Vec<JsString> {
    let mut lines = vec![format!("- PR: {}", pull.remote.url).into()];
    let judgment = pull.tier_judgment.get().filter(|_| pull.remote.state == RemotePullState::Open);
    if let Some(judgment) = judgment {
        let merge = match pull.merge_state {
            PullMergeState::NotRequested => "병합 미요청",
            PullMergeState::CiWaiting => "CI 대기",
            PullMergeState::ReviewWaiting => "리뷰 대기",
            PullMergeState::ReviewerShortage => "리뷰어 부족",
            PullMergeState::IntegrationNeeded => "대상 브랜치 통합 필요",
            PullMergeState::Blocked => "병합 조건 확인 중",
            PullMergeState::Queued => "병합 대기열",
            PullMergeState::Merged => "병합 완료",
            PullMergeState::Unknown => "unknown",
        };
        let approvals = format_number(judgment.required_approvals);
        lines.push(format!("- 리뷰 등급 {} · 필요 승인 {approvals}명 · {merge}", judgment.tier).into());
    }
    lines
}
