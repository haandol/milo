//! What an event asks for.

use control::{MalformedEvent, StepEvent, ended_conductor, is_announcement, scheduled_for};
use control_testkit::{MACHINE, execution_arn, execution_change};
use jsjson::{Object, obj};

const ANOTHER_MACHINE: &str = "arn:aws:states:ap-northeast-1:000000000000:stateMachine:another";

#[test]
fn the_schedules_input_says_when_its_pass_was_due() {
    let due = |event: &str| scheduled_for(event.as_bytes());
    assert_eq!(due(r#"{"scheduledAt":"2026-11-26T07:16:00Z"}"#), Some(1_795_677_360_000));
    assert_eq!(due(r#"{"scheduledAt":"2026-11-26T07:16:00.123456Z","other":1}"#), Some(1_795_677_360_123));
    assert!(due(r#"{"scheduledAt":"2028-02-29T07:16:00Z"}"#).is_some(), "a leap day");
}

#[test]
fn any_other_event_was_not_scheduled() {
    for event in [
        r#"{}"#,
        r#"null"#,
        r#""scheduled""#,
        r#"{"source":"milo.control","detail-type":"Milo state changed","detail":{}}"#,
        r#"{"source":"aws.states","detail-type":"Step Functions Execution Status Change","detail":{}}"#,
        r#"{"scheduledAt":"<aws.scheduler.scheduled-time>"}"#,
        r#"{"scheduledAt":1700000000000}"#,
        r#"{"scheduledAt":"yesterday"}"#,
        // An offset, a missing second and a date that does not exist are not the schedule's time either.
        r#"{"scheduledAt":"2026-11-26T07:16:00+09:00"}"#,
        r#"{"scheduledAt":"2026-11-26T07:16Z"}"#,
        r#"{"scheduledAt":"2026-02-29T07:16:00Z"}"#,
    ] {
        assert_eq!(scheduled_for(event.as_bytes()), None, "{event}");
    }
}

#[test]
fn an_ended_execution_names_its_conductor() {
    for status in ["SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED"] {
        let event = execution_change(obj! { "status" => status }, Object::new());
        assert_eq!(ended_conductor(&event, MACHINE).as_deref(), Some("conductor-1"), "{status}");
    }
}

#[test]
fn any_other_event_names_no_ended_conductor() {
    let detail = |detail| execution_change(detail, Object::new());
    let long = "x".repeat(81);
    let of_another = execution_arn("conductor-1", ANOTHER_MACHINE);
    for event in [
        b"{}".to_vec(),
        b"null".to_vec(),
        br#""conductor-1""#.to_vec(),
        br#"{"source":"milo.control","detail-type":"Milo state changed","detail":{}}"#.to_vec(),
        detail(obj! { "status" => "RUNNING" }),
        detail(obj! { "status" => "PENDING_REDRIVE" }),
        detail(obj! { "stateMachineArn" => ANOTHER_MACHINE, "executionArn" => &of_another }),
        detail(obj! { "executionArn" => &of_another }),
        detail(obj! { "executionArn" => execution_arn("conductor-2", MACHINE) }),
        detail(obj! { "name" => "", "executionArn" => execution_arn("", MACHINE) }),
        detail(obj! { "name" => &long, "executionArn" => execution_arn(&long, MACHINE) }),
        execution_change(Object::new(), obj! { "source" => "milo.control" }),
        execution_change(Object::new(), obj! { "detail-type" => "Step Functions State Machine Status Change" }),
    ] {
        assert_eq!(ended_conductor(&event, MACHINE), None, "{}", String::from_utf8_lossy(&event));
    }
}

#[test]
fn a_step_event_names_a_run_a_conductor_and_the_steps_taken() {
    let (hangul, emoji) = ("가".repeat(64), "😀".repeat(80));
    for (event, run_id, conductor, steps_taken) in [
        (r#"{"runId":"run-1","conductor":"conductor-1"}"#.to_owned(), "run-1", "conductor-1", 0),
        (r#"{"runId":"run-1","conductor":"conductor-1","loop":1999}"#.to_owned(), "run-1", "conductor-1", 1_999),
        (r#"{"loop":0,"conductor":"conductor-1","runId":"run-1"}"#.to_owned(), "run-1", "conductor-1", 0),
        // A name is counted in characters.
        (format!(r#"{{"runId":"{hangul}","conductor":"c","loop":1000000}}"#), &hangul, "c", 1_000_000),
        (format!(r#"{{"runId":"run-1","conductor":"{emoji}"}}"#), "run-1", &emoji, 0),
    ] {
        let read = StepEvent { run_id: run_id.to_owned(), conductor: conductor.to_owned(), steps_taken };
        assert_eq!(StepEvent::read(event.as_bytes()), Ok(read), "{event}");
    }
    // Half of a surrogate pair is one character too.
    let half = |rest: usize| format!(r#"{{"runId":"{}\ud800","conductor":"c"}}"#, "r".repeat(rest));
    assert!(StepEvent::read(half(63).as_bytes()).is_ok());
    assert_eq!(StepEvent::read(half(64).as_bytes()), Err(MalformedEvent));
}

#[test]
fn a_step_event_says_nothing_else() {
    for event in [
        r#"{"runId":"run-1","conductor":"conductor-1","actorId":"admin"}"#.to_owned(),
        r#"{"runId":"","conductor":"conductor-1"}"#.to_owned(),
        format!(r#"{{"runId":"{}","conductor":"c"}}"#, "r".repeat(65)),
        format!(r#"{{"runId":"run-1","conductor":"{}"}}"#, "c".repeat(81)),
        r#"{"runId":"run-1"}"#.to_owned(),
        r#"{"runId":"run-1","conductor":"c","loop":-1}"#.to_owned(),
        r#"{"runId":"run-1","conductor":"c","loop":1.5}"#.to_owned(),
        r#"{"runId":"run-1","conductor":"c","loop":1000001}"#.to_owned(),
        r#"{"runId":"run-1","conductor":"c","loop":"1"}"#.to_owned(),
        r#"{"runId":"run-1","conductor":"c","loop":null}"#.to_owned(),
        r#"{"runId":1,"conductor":"c"}"#.to_owned(),
        "[]".to_owned(),
        "null".to_owned(),
        r#""run-1""#.to_owned(),
    ] {
        assert_eq!(StepEvent::read(event.as_bytes()), Err(MalformedEvent), "{event}");
    }
}

#[test]
fn a_change_announcement_is_the_apis_only() {
    let is_announced = |event: &str| is_announcement(event.as_bytes());
    assert!(is_announced(r#"{"source":"milo.control","detail-type":"Milo state changed","detail":{"version":1}}"#));
    for event in [
        r#"{}"#,
        r#"null"#,
        r#"{"source":"milo.control"}"#,
        r#"{"source":"aws.states","detail-type":"Milo state changed"}"#,
        r#"{"source":"milo.control","detail-type":"Step Functions Execution Status Change"}"#,
    ] {
        assert!(!is_announced(event), "{event}");
    }
}
