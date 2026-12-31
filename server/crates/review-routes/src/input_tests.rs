use jsjson::{Object, Value, obj, parse_bytes};

use crate::input::{ReviewModeChange, Validation};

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
    let validation = |Validation { revision, example_ids }| -> Object {
        obj! { "revision" => revision, "exampleIds" => example_ids }
    };
    assert_read("validate", |body| Validation::read(body).ok().map(validation));

    let change = |ReviewModeChange { revision, mode }| -> Object {
        obj! { "revision" => revision, "mode" => mode.as_str() }
    };
    assert_read("reviewMode", |body| ReviewModeChange::read(body).ok().map(change));
}
