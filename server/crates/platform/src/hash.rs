//! The digests stored records are compared by.

use jsjson::{JsStr, Value};
use sha2::{Digest, Sha256};

/// The lowercase hex SHA-256 of a text's UTF-8, a lone surrogate as U+FFFD.
pub fn hash_text(text: impl AsRef<JsStr>) -> String {
    hex::encode(Sha256::digest(text.as_ref().well_formed().as_bytes()))
}

/// The lowercase hex SHA-256 of a value's JSON text, and of a string as [`hash_text`] has it. A large value the caller
/// keeps needs no copy: `hash_text(value.to_json())` is the same for all but a string.
///
/// `undefined`, which has no JSON text, panics.
pub fn hash(value: impl Into<Value>) -> String {
    match value.into() {
        Value::String(text) => hash_text(text),
        value => hash_text(value.to_json()),
    }
}
