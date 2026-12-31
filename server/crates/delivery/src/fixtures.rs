//! What the pure rules answered in `testdata/typescript-delivery.json`, for the unit tests.

use std::sync::LazyLock;

use jsjson::{Object, Value, parse};
use serde::de::DeserializeOwned;

static RECORDED: LazyLock<Object> = LazyLock::new(|| {
    let recording = parse(include_str!("../testdata/typescript-delivery.json")).expect("a recording");
    recording.as_object().expect("an object of rules").clone()
});

pub fn recorded(rule: &str) -> &'static Value {
    RECORDED.get(rule).unwrap_or_else(|| panic!("nothing recorded of {rule}"))
}

/// The recorded cases of the rule.
pub fn cases(rule: &str) -> impl Iterator<Item = &'static Object> {
    let cases = recorded(rule).as_array().expect("a list of cases");
    assert!(!cases.is_empty(), "no recorded case of {rule}");
    cases.iter().map(|case| case.as_object().expect("a case"))
}

pub fn read<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("a recorded value")
}
