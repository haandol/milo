//! The parts of a request several routes read, beside those of [`records::input`]. Whatever fails is `invalid_input`.

use base::Result;
use domain::Code;
use jsjson::{JsStr, Object, Value};
use records::input::{bounded_text, positive_integer, strict_object};

/// The revision of the record the body names: `{"revision": 3}` and nothing else.
pub fn revision(body: &Value) -> Result<f64> {
    positive_integer(strict_object(body, &["revision"])?, "revision")
}

/// The body that turns something of a record on or off, at the record's revision: `{"enabled": true, "revision": 3}`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Switch {
    pub is_enabled: bool,
    pub revision: f64,
}

impl Switch {
    pub fn read(body: &Value) -> Result<Switch> {
        let body = strict_object(body, &["enabled", "revision"])?;
        Ok(Switch { is_enabled: boolean(body.member("enabled"))?, revision: positive_integer(body, "revision")? })
    }
}

pub fn boolean(value: &Value) -> Result<bool> {
    Ok(value.as_bool().ok_or(Code::InvalidInput)?)
}

/// The value as a text.
pub fn text(value: &Value) -> Result<String> {
    Ok(value.as_js().ok_or(Code::InvalidInput)?.well_formed().into_owned())
}

/// The value as a text without the white space around it, of 1 to `max` code points then.
pub fn trimmed_text(value: &Value, max: usize) -> Result<String> {
    Ok(bounded_text(value.as_js().map(JsStr::trim), 1, max)?.well_formed().into_owned())
}

/// The value as one of the names `parse` knows.
pub fn name<T>(value: &Value, parse: impl FnOnce(&str) -> Option<T>) -> Result<T> {
    Ok(value.as_js().and_then(JsStr::to_str).and_then(parse).ok_or(Code::InvalidInput)?)
}

/// The value as a list, each item as `read` reads it.
pub fn list<T>(value: &Value, read: impl Fn(&Value) -> Result<T>) -> Result<Vec<T>> {
    value.as_array().ok_or(Code::InvalidInput)?.iter().map(read).collect()
}

/// The member as `read` reads it; None when the object has none.
pub fn optional<T>(object: &Object, key: &str, read: impl FnOnce(&Value) -> Result<T>) -> Result<Option<T>> {
    match object.member(key) {
        Value::Undefined => Ok(None),
        value => read(value).map(Some),
    }
}
