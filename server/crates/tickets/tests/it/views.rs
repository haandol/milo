//! What a ticket shows of its request.

use cstore::{
    Nullable, RequestSourceProvider, Run, RunKind, RunPhase, RunPlanReview, RunPlanReviewProblem, RunStatus,
    WorkRequest, WorkRequestSource, WorkRequestState,
};
use tickets::{
    AWAITING_BASELINE_NOTICE, AWAITING_MODEL_NOTICE, Children, Stage, TICKET_MARKER, TicketReviewState,
    ticket_body, view_ticket,
};

fn request(id: &str, state: WorkRequestState) -> WorkRequest {
    WorkRequest {
        id: id.to_owned(),
        title: "secret title".to_owned(),
        body: "secret body".to_owned(),
        created_at: 1.0,
        ..WorkRequest::new(WorkRequestSource::new(RequestSourceProvider::Jira), state)
    }
}

/// The comment's lines for a request without work, whose project's baseline awaits its adoption or not.
fn lines(state: WorkRequestState, review: &TicketReviewState<'_>, awaits_adoption: bool) -> Vec<String> {
    let view = view_ticket(&[&request("r", state)], &[], &[], None, review, awaits_adoption).expect("a view");
    view.lines.iter().map(|line| line.to_string()).collect()
}

/// While the project's baseline awaits an administrator's adoption, a request whose next step needs it says so after its
/// stage; a finished request and a baseline that holds say nothing more.
#[test]
fn a_ticket_shows_that_its_work_waits_for_the_baselines_adoption() {
    let direct = TicketReviewState::default();
    let reviewed = TicketReviewState { needed: true, ..TicketReviewState::default() };
    let waiting = [
        (WorkRequestState::Ready, &direct, "- 단계: 코드 수정 대기"),
        (WorkRequestState::Received, &reviewed, "- 단계: 티켓 리뷰 대기"),
        (WorkRequestState::NeedsDecision, &direct, "- 단계: ADR 결정 확인을 기다립니다."),
    ];
    for (state, review, stage) in waiting {
        assert_eq!(lines(state, review, true), [stage, AWAITING_BASELINE_NOTICE]);
    }
    let finished = [
        (WorkRequestState::Cancelled, "- 단계: 요청이 취소되었습니다."),
        (WorkRequestState::NoChange, "- 단계: 코드 변경이 필요 없다고 판단했습니다."),
    ];
    for (state, stage) in finished {
        assert_eq!(lines(state, &direct, true), [stage]);
    }
    assert_eq!(lines(WorkRequestState::Ready, &direct, false), ["- 단계: 코드 수정 대기"]);
}

/// While the ontology is on and no business model is adopted for the baseline, a ticket waiting for its review says why
/// and how it goes on; one whose review does not wait for the model says nothing of it.
#[test]
fn a_ticket_shows_that_its_review_waits_for_the_business_model() {
    let review = |needed, awaits_model| TicketReviewState { needed, awaits_model, ..TicketReviewState::default() };
    let waiting = lines(WorkRequestState::Received, &review(true, true), false);
    assert_eq!(waiting, ["- 단계: 티켓 리뷰 대기", AWAITING_MODEL_NOTICE]);
    assert_eq!(lines(WorkRequestState::Received, &review(true, false), false), ["- 단계: 티켓 리뷰 대기"]);
    assert_eq!(lines(WorkRequestState::Ready, &review(false, true), false), ["- 단계: 코드 수정 대기"]);
}

/// A split request shows its progress and none of its text.
#[test]
fn a_split_request_shows_only_fixed_text_and_counts() {
    let request = request("r", WorkRequestState::Split);
    let children = Some(Children { finished: 1, total: 3 });
    let view = view_ticket(&[&request], &[], &[], children, &TicketReviewState::default(), false).expect("a view");
    assert_eq!((view.stage, &view.ticket_review), (Some(Stage::Started), &None));
    assert_eq!(view.lines, ["- 단계: 하위 작업 진행 중 (1/3 끝남)"]);
    let body = format!("**Milo 진행 상황**\n- 단계: 하위 작업 진행 중 (1/3 끝남)\n\n{TICKET_MARKER}");
    assert_eq!(ticket_body(&view), body);
}

/// A request that planning returned waits for its ticket: the comment says why and what the requester does. An earlier
/// revision's planning is not told of, and a request that waits for a decision says that instead.
#[test]
fn a_ticket_tells_why_planning_returned_its_request() {
    const REASON: &str = "the file the scenario edits does not exist";
    const HOW: &str = "라벨을 떼면";
    let planned = |request_id: &str, updated_at| {
        let disputed = RunPlanReviewProblem { reason: REASON.to_owned(), scenario_id: "s".to_owned() };
        Run {
            id: format!("run-{request_id}"),
            request_id: Some(request_id.to_owned()),
            stage: "scope_review".to_owned(),
            phase: Some(RunPhase::Planning),
            created_at: updated_at,
            updated_at,
            plan_review: Nullable::Value(RunPlanReview { at: 1.0, problems: vec![disputed] }),
            ..Run::new(RunKind::Change, RunStatus::AwaitingUser)
        }
    };
    let latest = request("r", WorkRequestState::NeedsDecision);
    let earlier = WorkRequest { created_at: 0.0, ..request("earlier", WorkRequestState::Cancelled) };
    let body = |runs: &[&Run], labelled| {
        let state = TicketReviewState { labelled, ..TicketReviewState::default() };
        let view = view_ticket(&[&earlier, &latest], runs, &[], None, &state, false).expect("a view");
        ticket_body(&view).to_string()
    };
    let shows = |runs: &[&Run], labelled| {
        let body = body(runs, labelled);
        (body.contains(REASON), body.contains(HOW))
    };
    assert_eq!(shows(&[&planned("r", 2.0)], true), (true, true), "while the label is on");
    assert_eq!(shows(&[&planned("r", 2.0)], false), (true, false), "without a label");
    assert_eq!(shows(&[&planned("earlier", 1.0)], true), (false, false), "an earlier revision's planning");
    assert_eq!(shows(&[], true), (false, false), "a decision");
}
