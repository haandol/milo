use domain::{Code, code_of};
use jsjson::{Object, Value, arr, obj, parse_bytes};

use crate::input::{Switch, revision};

/// Compares what each recorded case of the body is read as, null for one that is refused.
fn assert_read(name: &str, read: impl Fn(&Value) -> Option<Object>) {
    let recording = include_bytes!("../testdata/typescript-input.json");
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
    let named = |revision| -> Object {
        obj! { "revision" => revision }
    };
    assert_read("revision", |body| revision(body).ok().map(named));

    let switched = |Switch { is_enabled, revision }| -> Object {
        obj! { "enabled" => is_enabled, "revision" => revision }
    };
    assert_read("writeBack", |body| Switch::read(body).ok().map(switched));
}

#[test]
fn a_body_that_is_missing_or_no_object_names_no_revision() {
    for body in [Value::Undefined, Value::Null, arr![], "x".into(), 1.0.into(), true.into()] {
        let refusal = revision(&body).expect_err("a refusal");
        assert_eq!(code_of(&refusal), Code::InvalidInput, "{body:?}");
    }
}
