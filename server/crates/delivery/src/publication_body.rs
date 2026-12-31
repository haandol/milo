//! What a pull request says of the change it carries: its title, the evidence for its reviewers, and why it waits.

use cstore::{
    BenchmarkArmResultStatus, BusinessVerificationScenario, CheckResult, FrozenDecision, Run, RunImprovement,
    RunScreenStatus, RunUiTestReport, RunUiTestReportScenario, RunUiTestReportScenarioBase, UiTestReportSkipReason,
    UiTestReportStatus, WorkRequest,
};
use domain::bootstrap_change;
use factory_loop_domain::enforcement_lines;
use js::prefix_utf16;
use jsjson::{JsStr, format_number};

/// The longest evidence line, in UTF-16 code units, so many checks and scenarios still fit a provider's description
/// limit.
const EVIDENCE_LINE: usize = 500;

/// Why a draft publication waits: its change needs a person's review.
pub(crate) const MANUAL_REVIEW: &str = "수동 검토가 필요한 변경입니다.";

/// What a bootstrap change's draft says, on the run and at the top of its pull request (see [`bootstrap_change`]).
pub(crate) const BOOTSTRAP_REVIEW: &str = "부트스트랩 변경입니다. 이 프로젝트의 활성 프로파일에 등록 개발 검사가 없어 Draft PR로만 게시했습니다. 리뷰 등급과 Milo 병합 대상이 아니며 사람이 검토·병합합니다. 이 PR이 들여온 검사는 병합 뒤 기준선과 프로파일 활성화를 거쳐야 등록 검사가 됩니다.";

/// The title mark of a bootstrap change's pull request.
const BOOTSTRAP_TITLE: &str = "[부트스트랩] ";

/// What a commit Milo adds after a publication carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaterCommitKind {
    /// The target integrated as it is.
    Integration,
    ConflictResolution,
    CiRepair,
}

impl LaterCommitKind {
    fn name(self) -> &'static str {
        match self {
            LaterCommitKind::Integration => "대상 브랜치 통합",
            LaterCommitKind::ConflictResolution => "충돌 해결",
            LaterCommitKind::CiRepair => "CI 수정",
        }
    }
}

/// A commit Milo adds to a pull request after the delivered run's publication, as its description states it.
#[derive(Clone, Copy, Debug)]
pub struct LaterCommit<'a> {
    pub kind: LaterCommitKind,
    /// The commit's task label, which its commit message carries as `Milo task <label>`.
    pub label: &'a str,
    /// The head the delivered run's own checks and scenarios belong to; None when none is recorded.
    pub evidence_head: Option<&'a str>,
    /// The target commit an integration brought in.
    pub target_sha: Option<&'a str>,
    /// The round whose changes the commit carries, with the development checks of its own workspace.
    pub round: Option<&'a Run>,
}

pub(crate) fn is_bootstrap(run: &Run) -> bool {
    bootstrap_change(run.kind, &run.profile.checks)
}

/// The pull request title of code work on a request with the title: a bootstrap change says it is one.
pub fn publication_title(title: &str, run: &Run) -> String {
    if is_bootstrap(run) { format!("{BOOTSTRAP_TITLE}{title}") } else { title.to_owned() }
}

/// The reason with the template error a delivered run ended on in front, so a failed change run delivered as a draft
/// still says that its work template failed; a run without one keeps the reason as it is.
pub fn with_template_error(run: &Run, reason: Option<&str>) -> Option<String> {
    let Some(error) = run.template_error.as_deref().filter(|error| !error.is_empty()) else {
        return reason.map(str::to_owned);
    };
    Some(match reason {
        None | Some("") => error.to_owned(),
        Some(reason) => format!("{error} {reason}"),
    })
}

/// The pull request description of code work.
///
/// The evidence that lets a reviewer match the remote pull request with the checked code comes first: the request and its
/// purpose, every fixed approved decision revision with the prerequisite decisions it was approved with, the source and
/// baseline, the actual development checks and business scenarios, and what is still unconfirmed. The copied request
/// text follows, so a provider that shortens long descriptions cuts the request text and never the evidence.
///
/// With `later`, Milo added its own commit after the run's publication: the run's checks and scenarios are shown as the
/// evidence of the head that publication produced, the new head is named by its commit and listed as not yet confirmed,
/// and a round that made the commit shows its own checks, so no earlier pass is read as the new head's.
///
/// Preview screens and UI test reports stay in Milo: the description gives their counts and where to see them.
pub fn publication_body(request: &WorkRequest, run: &Run, later: Option<&LaterCommit<'_>>) -> String {
    let commit = later.map(|later| format!("\"Milo task {}\"", later.label)).unwrap_or_default();
    let of = if later.is_some() { " (근거 head)" } else { "" };

    let mut lines = vec!["## Milo 전달 근거".to_owned(), String::new()];
    if is_bootstrap(run) {
        lines.extend([BOOTSTRAP_REVIEW.to_owned(), String::new()]);
    }
    lines.extend([
        format!("요청: {}", request.id),
        format!("변경 목적: {}", evidence_line(&request.title)),
        format!("작업: {}", run.id),
        format!("기준: {}", run.source_sha),
        format!("기준선: {}", run.baseline_id.as_deref().unwrap_or("미확인")),
    ]);
    if let Some(later) = later {
        let (run, head) = (&run.id, later.evidence_head.unwrap_or("미확인"));
        lines.push(format!("근거 head: {head} — 아래 개발 검사와 업무 시나리오는 작업 {run}가 게시한 이 head(커밋 \"Milo task {run}\")의 것입니다."));
        lines.push(format!(
            "현재 head: Milo가 더한 {} 커밋 {commit} — 개발 검사와 업무 시나리오로 아직 확인되지 않았습니다.",
            later.kind.name()
        ));
        lines.extend(later.target_sha.map(|target| format!("통합한 대상: {target}")));
    }
    let (approved, prerequisites): (Vec<_>, Vec<_>) =
        run.decision_revisions.iter().partition(|decision| run.decision_ids.contains(&decision.id));
    section(&mut lines, "승인 결정 개정:", decision_lines(&approved), "- 없음 (기존 계약의 수정)");
    section(&mut lines, "선행 결정 개정:", decision_lines(&prerequisites), "- 없음");
    section(&mut lines, &format!("개발 검사{of}:"), check_lines(&run.checks), "- 없음");
    if let Some((later, round)) = later.and_then(|later| Some((later, later.round?))) {
        let title =
            format!("{} 라운드 {}의 개발 검사 (이 커밋의 변경을 만든 작업 공간):", later.kind.name(), round.id);
        section(&mut lines, &title, check_lines(&round.checks), "- 없음");
    }
    section(&mut lines, &format!("업무 시나리오{of}:"), scenario_lines(run), "- 미확인");
    if let Some(screens) = screen_line(run) {
        lines.extend([String::new(), screens]);
    }
    if let Some(report) = &run.ui_test_report {
        lines.extend([String::new(), ui_test_line(&run.id, report, of)]);
    }
    lines.extend([String::new(), "미확인:".to_owned()]);
    if let Some(later) = later {
        let kind = later.kind.name();
        lines.push(evidence_line(&format!("- 현재 head의 개발 검사와 업무 시나리오 ({kind} 커밋 {commit})")));
    }
    lines.extend(unconfirmed_evidence(run).iter().map(|item| evidence_line(&format!("- {item}"))));
    lines.extend([String::new(), "## 원본 요청".to_owned(), String::new(), request.body.clone()]);
    lines.join("\n")
}

/// Appends a titled list, or `none` in place of an empty one.
fn section(lines: &mut Vec<String>, title: &str, items: Vec<String>, none: &str) {
    lines.extend([String::new(), title.to_owned()]);
    if items.is_empty() {
        lines.push(none.to_owned());
    } else {
        lines.extend(items);
    }
}

/// The line cut to [`EVIDENCE_LINE`] with an ellipsis.
fn evidence_line(text: &str) -> String {
    if JsStr::new(text).length() <= EVIDENCE_LINE {
        return text.to_owned();
    }
    format!("{}…", prefix_utf16(text, EVIDENCE_LINE - 1).well_formed())
}

fn decision_lines(decisions: &[&FrozenDecision]) -> Vec<String> {
    let line = |decision: &&FrozenDecision| {
        format!("- {}@{} ({})", decision.id, format_number(decision.revision), decision.digest)
    };
    decisions.iter().map(line).collect()
}

fn check_lines(checks: &[CheckResult]) -> Vec<String> {
    let line = |check: &CheckResult| {
        let exit = check.exit_code.map_or_else(|| "unknown".to_owned(), format_number);
        evidence_line(&format!("- {}: {} (exit {exit})", check.name, check.status.as_str()))
    };
    checks.iter().map(line).collect()
}

fn scenario_lines(run: &Run) -> Vec<String> {
    let scenarios = run.business_verification.iter().flat_map(|verification| &verification.scenarios);
    let line = |scenario: &BusinessVerificationScenario| {
        evidence_line(&format!(
            "- {}: {} · {} · {}",
            scenario.id,
            scenario.status.as_str(),
            scenario.criterion,
            scenario.expected_outcome
        ))
    };
    scenarios.map(line).collect()
}

/// What the run's own evidence leaves open: what only the pull request shows, and each check and scenario without a
/// result.
fn unconfirmed_evidence(run: &Run) -> Vec<String> {
    let mut open = vec!["외부 CI와 저장소 승인은 이 PR에서 따로 확인해야 합니다.".to_owned()];
    let unknown_checks = run.checks.iter().filter(|check| check.status == BenchmarkArmResultStatus::Unknown);
    open.extend(unknown_checks.map(|check| format!("개발 검사 {}", check.name)));
    match &run.business_verification {
        None => open.push("업무 시나리오 검증 결과".to_owned()),
        Some(verification) => {
            let scenarios = verification.scenarios.iter();
            let unknown = scenarios.filter(|scenario| scenario.status == BenchmarkArmResultStatus::Unknown);
            open.extend(unknown.map(|scenario| format!("업무 시나리오 {}", scenario.id)));
        }
    }
    open
}

fn screen_line(run: &Run) -> Option<String> {
    let screens = run.screens.as_deref().filter(|screens| !screens.is_empty())?;
    let count = |status: RunScreenStatus| screens.iter().filter(|screen| screen.status == status).count();
    Some(format!(
        "화면 증거: 변경 전·후 캡처 {}장, 미확인 {}장 · Milo 실행 {}에서 확인",
        count(RunScreenStatus::Captured),
        count(RunScreenStatus::Failed),
        run.id
    ))
}

/// The line of the run's UI test report, with `of` naming the evidence head after a later commit: the round it judged
/// and, when its tests ran, how many scenarios it tested, how many passed, failed and did not run after and before the
/// change, and how many screenshots it kept; otherwise why it did not run. Either way it says where to see the report,
/// and that the report decides nothing. No step, page text, image or account value reaches the description.
fn ui_test_line(run_id: &str, report: &RunUiTestReport, of: &str) -> String {
    let head = format!("UI 테스트{of}: 라운드 {}", format_number(report.round));
    let place = format!("Milo 실행 {run_id}에서 확인");
    if report.status != UiTestReportStatus::Ran {
        let reason = report.skip_reason.map_or("", skip_text);
        return format!("{head} · 실행하지 않음({reason}) · {place}");
    }
    let tally = |side: fn(&RunUiTestReportScenario) -> RunUiTestReportScenarioBase| {
        let count = |result| report.scenarios.iter().filter(|scenario| side(scenario) == result).count();
        format!(
            "통과 {}, 실패 {}, 미실행 {}",
            count(RunUiTestReportScenarioBase::Passed),
            count(RunUiTestReportScenarioBase::Failed),
            count(RunUiTestReportScenarioBase::NotRun)
        )
    };
    let screenshots: f64 = report.scenarios.iter().map(|scenario| scenario.screenshots).sum();
    format!(
        "{head} · 시나리오 {}개 · 변경 후 {} · 변경 전 {} · 스크린샷 {}장 · 판정에 쓰지 않는 리뷰 근거 · {place}",
        report.scenarios.len(),
        tally(|scenario| scenario.candidate),
        tally(|scenario| scenario.base),
        format_number(screenshots)
    )
}

/// Why the run's latest evaluation ran no UI tests.
fn skip_text(reason: UiTestReportSkipReason) -> &'static str {
    match reason {
        UiTestReportSkipReason::NoTests => "화면 단계 없음",
        UiTestReportSkipReason::ScenarioFailed => "시나리오 실패",
        UiTestReportSkipReason::Unproven => "실행 근거 없는 시나리오",
        UiTestReportSkipReason::NotRun => "평가 미완료",
        UiTestReportSkipReason::TimeExhausted => "시간 부족",
    }
}

/// The description of an improvement request's pull request: each point with its cause, evidence requests and
/// enforcement, how many points only guidance enforces, the files the change wrote, and why it stays a draft when it does.
pub fn improvement_body(run: &Run, improvement: &RunImprovement) -> String {
    let mut lines = ["Milo 팩토리 마일로 루프의 개선 요청입니다.", "", "개선점:"].map(str::to_owned).to_vec();
    lines.extend(enforcement_lines(&improvement.points));
    lines.extend([String::new(), "바뀐 파일:".to_owned()]);
    lines.extend(run.changes.iter().map(|change| format!("- {}", change.path)));
    if let Some(reason) = improvement.draft_reason.as_deref().filter(|reason| !reason.is_empty()) {
        lines.extend([String::new(), format!("Draft인 이유: {reason}")]);
    }
    lines.extend([
        String::new(),
        "Milo는 이 PR을 병합하지 않습니다. 관리자가 검토해 병합하고 활성화합니다.".to_owned(),
    ]);
    lines.join("\n")
}
