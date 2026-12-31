//! What a pull request says of the change it carries.

use cstore::{
    Cause, ImprovementPoint, ImprovementPointEnforcement, ImprovementPointProposal, Nullable,
    RequestSourceProvider, Run, RunImprovement, RunKind, RunStatus, RunUiTestReport, RunUiTestReportScenario,
    RunUiTestReportScenarioBase, ScreenSide, UiTestReportSkipReason, UiTestReportStatus, WorkRequest,
    WorkRequestSource, WorkRequestState,
};
use jsjson::{JsStr, Object, Value};

use crate::batches::{ENDED_PULL_OPEN, PERSONS_PULL_OPEN};
use crate::fixtures::{cases, read, recorded};
use crate::publication_body::{
    BOOTSTRAP_REVIEW, LaterCommit, LaterCommitKind, MANUAL_REVIEW, improvement_body, publication_body,
    publication_title, with_template_error,
};
use crate::settlement::{REWRITTEN_REASON, UNIDENTIFIED_REASON};

const LATER_COMMITS: [LaterCommitKind; 3] =
    [LaterCommitKind::Integration, LaterCommitKind::ConflictResolution, LaterCommitKind::CiRepair];

/// The kind's name in the recording.
fn recorded_name(kind: LaterCommitKind) -> &'static str {
    match kind {
        LaterCommitKind::Integration => "integration",
        LaterCommitKind::ConflictResolution => "conflict_resolution",
        LaterCommitKind::CiRepair => "ci_repair",
    }
}

fn empty_run() -> Run {
    Run::new(RunKind::Change, RunStatus::Completed)
}

fn request(case: &Object) -> WorkRequest {
    let request = case.object("request").expect("a request");
    WorkRequest {
        id: request.text("id"),
        title: request.text("title"),
        body: request.text("body"),
        ..WorkRequest::new(WorkRequestSource::new(RequestSourceProvider::Direct), WorkRequestState::Ready)
    }
}

fn later_commit<'a>(later: &'a Object, round: Option<&'a Run>) -> LaterCommit<'a> {
    let text = |key: &str| later.string(key).and_then(JsStr::to_str);
    let kind = LATER_COMMITS.into_iter().find(|kind| text("kind") == Some(recorded_name(*kind)));
    LaterCommit {
        kind: kind.expect("a known kind"),
        label: text("label").expect("a label"),
        evidence_head: text("evidenceHead"),
        target_sha: text("targetSha"),
        round,
    }
}

/// The case's run. The recording names the sides of a screen as no record does.
fn run(case: &Object) -> Run {
    let mut run = case.object("run").expect("a run").clone();
    for screen in run.get_mut("screens").and_then(Value::as_array_mut).into_iter().flatten() {
        let screen = screen.as_object_mut().expect("a screen");
        let side = if screen.text("side") == "before" { ScreenSide::Base } else { ScreenSide::Candidate };
        screen.set("side", side.as_str());
    }
    read(&run.into())
}

/// Calls `check` with each recorded description: its request, its run, the later commit it is written after, and it.
fn each_description(check: impl Fn(&WorkRequest, &Run, Option<&LaterCommit<'_>>, &str)) {
    for case in cases("bodies") {
        let (request, run) = (request(case), run(case));
        for described in case.array("bodies").expect("descriptions") {
            let described = described.as_object().expect("a description");
            let later = described.object("later");
            let round: Option<Run> =
                later.and_then(|later| later.object("round")).map(|round| read(&round.clone().into()));
            let later = later.map(|later| later_commit(later, round.as_ref()));
            check(&request, &run, later.as_ref(), &described.text("body"));
        }
    }
}

/// The description puts the fixed decision revisions and the check evidence before the request text, and a bootstrap
/// change says it is one. The recording names a console where Milo names the run.
#[test]
fn a_description_gives_the_evidence_before_the_request() {
    each_description(|request, run, later, body| {
        let console = format!("Milo 콘솔의 실행 {} 상세에서 확인", run.id);
        let wanted = body.replacen(&console, &format!("Milo 실행 {}에서 확인", run.id), 1);
        assert_eq!(publication_body(request, run, later), wanted, "after {later:?}");
    });
}

#[test]
fn the_title_of_a_bootstrap_change_says_it_is_one() {
    for case in cases("bodies") {
        let title = publication_title(&request(case).title, &run(case));
        assert_eq!(title, case.text("title"), "{}", case.text("name"));
    }
}

#[test]
fn a_template_error_comes_before_the_reason() {
    for case in cases("templateErrors") {
        let text = |key: &str| case.string(key).and_then(JsStr::to_str);
        let template_error = text("templateError").map_or(Nullable::Null, |error| error.to_owned().into());
        let run = Run { template_error, ..empty_run() };
        assert_eq!(with_template_error(&run, text("reason")).as_deref(), text("result"), "{case:?}");
    }
}

/// People and later runs meet these texts on records already written.
#[test]
fn the_reasons_a_publication_waits_or_was_settled_keep_their_texts() {
    let constants = recorded("constants");
    let applied = constants.member("applied");
    for (text, wanted) in [
        (MANUAL_REVIEW, constants.member("manualReview")),
        (BOOTSTRAP_REVIEW, constants.member("bootstrapReview")),
        (PERSONS_PULL_OPEN, constants.member("personsPullOpen")),
        (ENDED_PULL_OPEN, constants.member("endedPullOpen")),
        (REWRITTEN_REASON, applied.member("rewritten").member("reason")),
        (UNIDENTIFIED_REASON, applied.member("unidentified").member("reason")),
    ] {
        assert_eq!(wanted.as_js().and_then(JsStr::to_str), Some(text));
    }
}

/// The recording has neither the enforcement of a point, which one recorded without a kind and without a registered check
/// reads as guidance, nor the count of the points only guidance enforces. Every other line is as recorded.
#[test]
fn an_improvement_description_gives_its_points_files_and_draft_reason() {
    for case in cases("improvements") {
        // The recording names a cause no record holds.
        let recording = case.to_json().replace("missing_check", Cause::KnowledgeGap.as_str());
        let recording = jsjson::parse(recording).expect("the case");
        let recorded_run = recording.member("run");
        let improvement: RunImprovement = read(recorded_run.member("improvement"));
        let run = Run { changes: read(recorded_run.member("changes")), ..empty_run() };

        let mut wanted = recording.as_object().expect("the case").text("body");
        for point in &improvement.points {
            let requests = point.request_ids.join(", ");
            let line = format!("- {} ({}): 근거 요청 {requests}\n", point.id, point.cause.as_str());
            let enforced = format!("{} · 강제 방식: 지침 문장\n", line.trim_end());
            wanted = wanted.replacen(&line, &enforced, 1);
        }
        let count = format!("\n지침 문장만으로 고친 개선점: {}개\n\n바뀐 파일:", improvement.points.len());
        wanted = wanted.replacen("\n\n바뀐 파일:", &count, 1);
        assert_eq!(improvement_body(&run, &improvement), wanted);
    }
}

#[test]
fn improvement_bodies_state_how_each_point_is_enforced() {
    let point = |id: &str, cause, requests: &[&str], enforcement| ImprovementPoint {
        id: id.to_owned(),
        request_ids: requests.iter().map(|request| (*request).to_owned()).collect(),
        enforcement,
        ..ImprovementPoint::new(cause)
    };
    let planned = ImprovementPointProposal {
        registered_check: Some("lint가 아키텍처 규칙을 확인합니다.".to_owned()),
        ..Default::default()
    };
    let points = vec![
        point("p-1", Cause::InstructionIgnored, &["r-1", "r-2"], Some(ImprovementPointEnforcement::Registered)),
        point("p-2", Cause::WorkflowInefficient, &["r-3"], Some(ImprovementPointEnforcement::HarnessCheck)),
        point("p-3", Cause::EnvironmentGap, &["r-4"], Some(ImprovementPointEnforcement::Guidance)),
        // Recorded before points had a kind: its proposal plans a registered check.
        ImprovementPoint { proposal: planned, ..point("p-4", Cause::InstructionIgnored, &["r-5"], None) },
    ];
    let body = improvement_body(&empty_run(), &RunImprovement { points, ..Default::default() });
    let lines: Vec<&str> =
        body.lines().filter(|line| line.contains("강제 방식") || line.contains("개선점: ")).collect();
    assert_eq!(
        lines,
        [
            "- p-1 (instruction_ignored): 근거 요청 r-1, r-2 · 강제 방식: 등록 검사",
            "- p-2 (workflow_inefficient): 근거 요청 r-3 · 강제 방식: 하네스 검사",
            "- p-3 (environment_gap): 근거 요청 r-4 · 강제 방식: 지침 문장",
            "- p-4 (instruction_ignored): 근거 요청 r-5 · 강제 방식: 등록 검사",
            "지침 문장만으로 고친 개선점: 1개",
        ]
    );
}

/// A report of UI tests that ran.
fn ran() -> RunUiTestReport {
    use RunUiTestReportScenarioBase::{Failed, NotRun, Passed};
    let scenario = |id: &str, base, candidate, screenshots| RunUiTestReportScenario {
        scenario_id: id.to_owned(),
        screenshots,
        ..RunUiTestReportScenario::new(base, candidate)
    };
    RunUiTestReport {
        report_id: "report".to_owned(),
        round: 3.0,
        plan_revision: 2.0,
        refused: 1.0,
        scenarios: vec![
            scenario("lookup", Passed, Failed, 2.0),
            scenario("export", Passed, Passed, 1.0),
            scenario("audit", Failed, NotRun, 0.0),
        ],
        ..RunUiTestReport::new(UiTestReportStatus::Ran)
    }
}

fn skipped(reason: UiTestReportSkipReason) -> RunUiTestReport {
    RunUiTestReport {
        report_id: "report".to_owned(),
        round: 2.0,
        plan_revision: 1.0,
        skip_reason: Some(reason),
        ..RunUiTestReport::new(UiTestReportStatus::Skipped)
    }
}

fn position(body: &str, text: &str) -> usize {
    body.find(text).unwrap_or_else(|| panic!("no {text:?} in\n{body}"))
}

/// The description of a run whose latest evaluation reports UI tests gives them one line, after the screen evidence and
/// before what is unconfirmed; after a later commit it names the evidence head. It says where in Milo to see them, and
/// nothing else of the description changes.
#[test]
fn a_ui_test_report_is_one_line_of_the_evidence() {
    let ran = "라운드 3 · 시나리오 3개 · 변경 후 통과 1, 실패 1, 미실행 1 · 변경 전 통과 2, 실패 1, 미실행 0 · 스크린샷 3장 · 판정에 쓰지 않는 리뷰 근거";
    let reports = [
        (self::ran(), ran),
        (skipped(UiTestReportSkipReason::NoTests), "라운드 2 · 실행하지 않음(화면 단계 없음)"),
        (skipped(UiTestReportSkipReason::ScenarioFailed), "라운드 2 · 실행하지 않음(시나리오 실패)"),
        (skipped(UiTestReportSkipReason::Unproven), "라운드 2 · 실행하지 않음(실행 근거 없는 시나리오)"),
        (skipped(UiTestReportSkipReason::NotRun), "라운드 2 · 실행하지 않음(평가 미완료)"),
        (skipped(UiTestReportSkipReason::TimeExhausted), "라운드 2 · 실행하지 않음(시간 부족)"),
    ];
    each_description(|request, run, later, _| {
        let without = publication_body(request, &Run { ui_test_report: None, ..run.clone() }, later);
        let of = if later.is_some() { " (근거 head)" } else { "" };
        for (report, said) in &reports {
            let reported = Run { ui_test_report: Some(report.clone()), ..run.clone() };
            let body = publication_body(request, &reported, later);
            let line = format!("\n\nUI 테스트{of}: {said} · Milo 실행 {}에서 확인", run.id);
            let place = position(&body, &line);
            assert!(place > position(&body, "\n업무 시나리오") && place < position(&body, "\n미확인:"), "{body}");
            assert!(body.find("\n화면 증거:").is_none_or(|screens| screens < place), "{body}");
            assert_eq!(body.replacen(&line, "", 1), without);
        }
    });
}
