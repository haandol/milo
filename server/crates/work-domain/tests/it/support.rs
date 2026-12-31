use jsjson::{JsStr, Object, Value};
use serde::de::DeserializeOwned;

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

pub fn decode<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).unwrap_or_else(|error| panic!("{}: {error}", value.to_json()))
}

/// The recorded text as a contract holds it.
pub fn text(value: &Value) -> String {
    value.as_js().expect("a recorded text").well_formed().into_owned()
}

/// The value's JSON with every object's members sorted: a record's key order is not part of its meaning.
pub fn content(value: &Value) -> String {
    sorted(value).to_json()
}

/// [`content`] of a contract value.
pub fn content_of<T: serde::Serialize>(value: &T) -> String {
    content(&jsjson::to_value(value).expect("a contract value has JSON"))
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(members) => {
            let mut keys: Vec<&JsStr> = members.keys().collect();
            keys.sort();
            keys.into_iter().map(|key| (key, sorted(members.member(key)))).collect::<Object>().into()
        }
        _ => value.clone(),
    }
}
