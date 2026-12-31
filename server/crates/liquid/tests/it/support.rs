//! The request, the inputs and the checks the tests share.

use cstore::{RequestSourceProvider, TicketSnapshot, WorkRequestSource};
use liquid::{
    TemplateBlocker, TemplateError, TemplateInput, TemplateIssue, TemplateRequest, render_work_template,
    template_problem,
};

/// 2026-12-06T09:08:09.123Z.
pub const NOW: i64 = 1_796_540_889_123;

pub fn utc(year: i64, month: i64, day: i64) -> f64 {
    js::utc_millis(year, month, day, 0, 0, 0, 0) as f64
}

pub fn request() -> TemplateRequest {
    TemplateRequest {
        id: "request-1".into(),
        title: "Fix the order lookup".into(),
        body: "Orders of other users are visible.".into(),
        source: WorkRequestSource {
            object_id: "lin_1".into(),
            revision: "r1".into(),
            url: Some("https://linear.app/x/ABC-7".into()),
            ..WorkRequestSource::new(RequestSourceProvider::Linear)
        },
        created_at: utc(2026, 11, 20),
        updated_at: utc(2026, 11, 21),
        ticket: Some(TicketSnapshot {
            created_at: Some(utc(2026, 11, 19)),
            identifier: Some("ABC-7".into()),
            labels: vec!["agent".into()],
            observed_at: utc(2026, 11, 21),
            priority: Some(2.0),
            state: Some("In Progress".into()),
        }),
    }
}

pub fn issue() -> TemplateIssue {
    TemplateIssue::of(&request()).unwrap()
}

/// A request of Milo's own, without a ticket or a provider.
pub fn direct_request() -> TemplateRequest {
    TemplateRequest { source: WorkRequestSource::new(RequestSourceProvider::Direct), ticket: None, ..request() }
}

/// What one body is judged under: a ticket with labels and a request without a ticket, each on its first round and
/// on a later one.
pub fn inputs() -> [TemplateInput; 4] {
    let ticketless = TemplateIssue::of(&direct_request()).unwrap();
    [
        TemplateInput { issue: issue(), attempt: None },
        TemplateInput { issue: issue(), attempt: Some(2.0) },
        TemplateInput { issue: ticketless.clone(), attempt: None },
        TemplateInput { issue: ticketless, attempt: Some(1.0) },
    ]
}

/// The ticketed input with a blocker.
pub fn blocked() -> TemplateInput {
    let [mut input, ..] = inputs();
    input.issue.blocked_by = vec![TemplateBlocker {
        id: Some("lin_2".into()),
        identifier: Some("ABC-2".into()),
        state: Some("In Review".into()),
    }];
    input
}

pub fn render(body: &str, input: &TemplateInput) -> Result<String, TemplateError> {
    render_work_template(body, input, &|| NOW)
}

/// Checks that a body fails under every input and that its problem, which never echoes the body, tells so.
pub fn assert_fails(label: &str, body: &str, error: TemplateError) {
    for (index, input) in inputs().iter().enumerate() {
        assert_eq!(render(body, input), Err(error), "{label}, input {index}: {body}");
    }
    let expected = match error {
        TemplateError::Parse => "지원하지 않는",
        TemplateError::Render => "정의되지 않은 변수",
    };
    let problem = template_problem(body).unwrap_or_default();
    assert!(problem.contains(expected), "{label}: {body}: {problem}");
}

/// The body with a tag in each place one can stand.
pub fn everywhere(tag: &str) -> [String; 4] {
    [
        format!("{tag} Go."),
        format!("{{% for l in issue.labels %}}{tag}{{% endfor %}}Go."),
        format!("{{% if attempt %}}{tag}{{% endif %}}Go."),
        format!("{{% if false %}}{tag}{{% endif %}}Go."),
    ]
}
