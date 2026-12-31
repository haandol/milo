//! The digests that bind a proof, a rubric or a comment to exactly what it was made for. They are compared with stored
//! ones, so the bytes they are made of never change.

use jsjson::{JsStr, Object, Value};
use sha2::{Digest, Sha256};

/// The SHA-256, in hex, of a string's own bytes, or of the JSON of any other value in its member order.
///
/// # Panics
///
/// When the value is undefined, which has no JSON.
pub(crate) fn digest(value: &Value) -> String {
    match value {
        Value::String(text) => digest_text(text),
        _ => sha256(value.to_json().as_bytes()),
    }
}

pub(crate) fn digest_text(text: impl AsRef<JsStr>) -> String {
    sha256(text.as_ref().as_bytes())
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The value, or null when it is undefined, which has no digest.
pub(crate) fn or_null(value: &Value) -> &Value {
    if value.is_undefined() { &Value::Null } else { value }
}

/// The evidence text of a JSON value: its JSON with the keys of every object in `localeCompare` order. Key order is a
/// detail of transport; the order of lists and every value are part of the evidence.
///
/// # Panics
///
/// When the value is undefined, which has no JSON.
pub fn evidence_payload(value: &Value) -> String {
    in_locale_order(value).to_json()
}

fn in_locale_order(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(in_locale_order).collect(),
        Value::Object(object) => {
            let mut members: Vec<_> = object.iter().collect();
            members.sort_by(|(a, _), (b, _)| js::locale_compare(a, b));
            members.into_iter().map(|(key, member)| (key, in_locale_order(member))).collect::<Object>().into()
        }
        other => other.clone(),
    }
}
