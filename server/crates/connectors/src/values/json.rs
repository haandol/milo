use std::fmt;
use std::sync::LazyLock;

use jsjson::{JsStr, Object, Value};

/// A provider answer whose shape is not the one that was read: no object, list, string or number where the provider
/// documents one. It is no public failure, so it reaches people only as an internal error, never as the provider's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrongShape;

impl fmt::Display for WrongShape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a provider answer of another shape")
    }
}

impl std::error::Error for WrongShape {}

/// The value as an object; null and lists are none.
pub fn object(value: &Value) -> Result<&Object, WrongShape> {
    value.as_object().ok_or(WrongShape)
}

/// The value as a list of objects.
pub fn objects(value: &Value) -> Result<Vec<&Object>, WrongShape> {
    value.as_array().ok_or(WrongShape)?.iter().map(object).collect()
}

/// The value as a string.
pub fn string(value: &Value) -> Result<&JsStr, WrongShape> {
    value.as_js().ok_or(WrongShape)
}

/// The value as text: a string with each lone surrogate as U+FFFD.
pub fn text(value: &Value) -> Result<String, WrongShape> {
    Ok(string(value)?.well_formed().into_owned())
}

/// The value as a list of texts.
pub fn texts(value: &Value) -> Result<Vec<String>, WrongShape> {
    value.as_array().ok_or(WrongShape)?.iter().map(text).collect()
}

/// The value as a finite number.
pub fn number(value: &Value) -> Result<f64, WrongShape> {
    value.as_number().filter(|number| number.is_finite()).ok_or(WrongShape)
}

/// The member of an object as an object: an empty one when it is absent or neither an object nor a list. A list has the
/// wrong shape.
pub fn child(object: &Object, key: impl AsRef<JsStr>) -> Result<&Object, WrongShape> {
    match object.member(key) {
        Value::Object(child) => Ok(child),
        Value::Array(_) => Err(WrongShape),
        _ => Ok(&EMPTY),
    }
}

static EMPTY: LazyLock<Object> = LazyLock::new(Object::new);

/// The member of an item a provider listed, as JavaScript reads `item[key]`: undefined for another primitive than null and
/// undefined, which have no members to read.
pub fn item_member(item: &Value, key: impl AsRef<JsStr>) -> Result<&Value, WrongShape> {
    if item.is_nullish() { Err(WrongShape) } else { Ok(item.member(key)) }
}

/// The [`child`] of an item a provider listed, which may be no object (see [`item_member`]).
pub fn item_child(item: &Value, key: impl AsRef<JsStr>) -> Result<&Object, WrongShape> {
    match item {
        Value::Null | Value::Undefined => Err(WrongShape),
        Value::Object(object) => child(object, key),
        _ => Ok(&EMPTY),
    }
}

/// The value as a number, as JavaScript's `Number(value)` converts one. A number in another base past 64 bits is none.
pub fn js_number(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(value) => f64::from(*value),
        Value::Number(number) => *number,
        Value::String(text) => number_of(text),
        Value::Array(_) => number_of(&js::string(value)),
        Value::Undefined | Value::Object(_) | Value::Raw(_) => f64::NAN,
    }
}

fn number_of(text: &JsStr) -> f64 {
    let Some(text) = text.trim().to_str() else { return f64::NAN };
    match text {
        "" => return 0.0,
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let radix = match text.as_bytes() {
        [b'0', b'x' | b'X', _, ..] => 16,
        [b'0', b'o' | b'O', _, ..] => 8,
        [b'0', b'b' | b'B', _, ..] => 2,
        _ => 10,
    };
    if radix != 10 {
        let digits = &text[2..];
        // The standard library reads a sign too, which JavaScript does not after a prefix.
        let number = if digits.starts_with('+') { None } else { u64::from_str_radix(digits, radix).ok() };
        return number.map_or(f64::NAN, |number| number as f64);
    }
    // The standard library also reads `inf` and `nan`.
    let is_decimal = text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'));
    if is_decimal { text.parse().unwrap_or(f64::NAN) } else { f64::NAN }
}
