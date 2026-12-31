use jsjson::{Object, Value, obj, parse_bytes};
use projects::FeedbackInput;
use runs::Settlement;

use crate::input::{NewRun, WriteSettlement, feedback_input, settlement};

/// Compares what each recorded case of the body is read as, null for one that is refused.
fn assert_read(name: &str, read: impl Fn(&Value) -> Option<Object>) {
    let recording = include_bytes!("../../routes/testdata/typescript-input.json");
    let cases = parse_bytes(recording).expect("the recording");
    let cases =
        cases.as_array().expect("a list of cases").iter().filter(|case| case.member("schema") == &name.into());
    let cases: Vec<_> = cases.collect();
    assert!(!cases.is_empty(), "no recorded case of {name}");
    for case in cases {
        let read = read(case.member("input"));
        assert_eq!(&Value::or_null(read), case.member("output"), "{case:?}");
    }
}

#[test]
fn the_bodies_are_read_as_recorded() {
    let run = |NewRun { kind, request_id }| -> Object {
        obj! { "kind" => kind.as_str(), "requestId" => Value::or_null(request_id) }
    };
    assert_read("run", |body| NewRun::read(body).ok().map(run));

    let settled = |Settlement { revision, reason }| -> Object {
        obj! { "revision" => revision, "reason" => reason }
    };
    assert_read("settlement", |body| settlement(body).ok().map(settled));
    let written = |WriteSettlement { settlement, outcome }| {
        outcome.into_iter().fold(settled(settlement), |written, outcome| written.with("outcome", outcome.as_str()))
    };
    assert_read("writeSettlement", |body| WriteSettlement::read(body).ok().map(written));

    let feedback = |FeedbackInput { target_type, target_id, body }| -> Object {
        obj! { "targetType" => target_type, "targetId" => target_id, "body" => body }
    };
    assert_read("feedback", |body| feedback_input(body).ok().map(feedback));
}
