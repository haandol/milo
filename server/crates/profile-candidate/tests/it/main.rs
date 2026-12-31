testmods::dir!("tests/it");

use std::sync::LazyLock;

use jsjson::{Object, Value};

/// What the recorded schema answered for each candidate.
static RECORDED: LazyLock<Value> = LazyLock::new(|| {
    jsjson::parse(include_str!("../../testdata/typescript-candidate-schema.json")).expect("the recording is JSON")
});

fn cases() -> impl Iterator<Item = &'static Object> {
    RECORDED.member("cases").as_array().expect("a list of cases").iter().filter_map(Value::as_object)
}

/// The recorded candidate of a label.
fn input(label: &str) -> &'static Value {
    let case = cases().find(|case| case.text("label") == label).expect("a case of this label");
    case.member("input")
}
