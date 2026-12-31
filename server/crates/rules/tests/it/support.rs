use jsjson::{JsStr, Object, Value};

/// A recording of `testdata/`: what the rules answered for fixed inputs.
pub fn recorded(name: &str) -> Value {
    let path = format!("{}/testdata/{name}", env!("CARGO_MANIFEST_DIR"));
    #[expect(clippy::disallowed_methods, reason = "a test reads its recording")]
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    jsjson::parse_bytes(&bytes).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// The recorded cases under a name.
pub fn cases(recording: &Value, name: &str) -> Vec<Object> {
    let cases = recording.member(name).as_array().unwrap_or_else(|| panic!("no recorded {name}"));
    assert!(!cases.is_empty(), "no recorded {name}");
    cases.iter().map(|case| case.as_object().expect("a recorded case is an object").clone()).collect()
}

pub fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// The recorded text; None for null.
pub fn text_or_none(value: &Value) -> Option<String> {
    value.as_js().map(JsStr::lossy).map(Into::into)
}
