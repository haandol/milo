//! How the doubles read the JSON of a runner's input.

use jsjson::{Object, Value};

/// The items of an array; none for another value.
pub fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_default()
}

/// The text of a string; empty for another value.
pub fn text(value: &Value) -> String {
    value.as_js().map(|text| text.lossy().into_owned()).unwrap_or_default()
}

/// The `id` of each value.
pub fn ids<'a>(values: impl IntoIterator<Item = &'a Value>) -> Value {
    values.into_iter().map(|value| value.member("id").clone()).collect()
}

/// The values without repeats, in their first order.
pub fn unique<'a>(values: impl IntoIterator<Item = &'a Value>) -> Vec<&'a Value> {
    let mut kept: Vec<&Value> = Vec::new();
    for value in values {
        if !kept.contains(&value) {
            kept.push(value);
        }
    }
    kept
}

/// The first snapshot file of the input whose path the condition takes.
pub fn file(input: &Object, takes: impl Fn(&str) -> bool) -> Option<&Value> {
    items(input.member("snapshot").member("files")).iter().find(|file| takes(&text(file.member("path"))))
}

/// What cites the text `quote` of a snapshot file.
pub fn citation(file: &Value, quote: &str) -> Value {
    jsjson::obj! { "path" => file.member("path"), "digest" => file.member("digest"), "quote" => quote }.into()
}
