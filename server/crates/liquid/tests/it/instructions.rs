//! The `issue` variable of a request, and the refusal of a time no date has.

use liquid::{InvalidTime, TemplateIssue, TemplateRequest};

use crate::support::{direct_request, issue, request};

#[test]
fn an_issue_is_its_requests_original_ticket() {
    let issue = issue();
    assert_eq!(issue.id, "lin_1");
    assert_eq!(issue.state.as_deref(), Some("In Progress"));
    assert_eq!(issue.priority, Some(2.0));
    assert_eq!(issue.created_at.as_deref(), Some("2026-11-19T00:00:00.000Z"));
}

#[test]
fn an_issue_is_the_request_itself_when_there_is_no_ticket() {
    let issue = TemplateIssue::of(&direct_request()).unwrap();
    assert_eq!((issue.id.as_str(), issue.identifier.as_str()), ("request-1", "request-1"));
    assert_eq!((issue.state, issue.url), (None, None));
    assert!(issue.labels.is_empty());
}

#[test]
fn a_time_outside_the_range_of_a_date_is_refused_and_one_that_is_none_is_null() {
    let updated = |updated_at: f64| TemplateIssue::of(&TemplateRequest { updated_at, ..request() });
    assert_eq!(updated(9e15), Err(InvalidTime));
    assert_eq!(updated(f64::NAN).unwrap().updated_at, None);
    assert_eq!(updated(8.64e15).unwrap().updated_at.as_deref(), Some("+275760-09-13T00:00:00.000Z"));
}
