//! The checks of the JSON a caller sends: whatever fails one is `invalid_input`.

use base::Result;
use domain::{Code, fail};
use jsjson::{JsStr, Object, Value};
use serde::de::DeserializeOwned;

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The input as an object without a key outside `allowed`.
pub(crate) fn strict_object<'a>(input: &'a Value, allowed: &[&str]) -> Result<&'a Object> {
    match input.as_object() {
        Some(object) if object.keys().all(|key| allowed.iter().any(|allowed| key == *allowed)) => Ok(object),
        _ => fail(Code::InvalidInput),
    }
}

/// The member as a safe integer above zero.
pub(crate) fn positive_integer(object: &Object, key: &str) -> Result<f64> {
    let number =
        object.number(key).filter(|number| *number > 0.0 && number.fract() == 0.0 && *number <= MAX_SAFE_INTEGER);
    Ok(number.ok_or(Code::InvalidInput)?)
}

/// The text when there is one of `min` to `max` code points.
pub(crate) fn text(text: Option<&JsStr>, min: usize, max: usize) -> Result<&JsStr> {
    let text = text.filter(|text| (min..=max).contains(&text.code_point_count()));
    Ok(text.ok_or(Code::InvalidInput)?)
}

/// The value as a list of texts of `min` to `max` code points each.
pub(crate) fn texts(value: &Value, min: usize, max: usize) -> Result<Vec<String>> {
    let items = value.as_array().ok_or(Code::InvalidInput)?;
    items.iter().map(|item| Ok(text(item.as_js(), min, max)?.well_formed().into_owned())).collect()
}

/// The value as what the named document of the runtime contract describes.
pub(crate) fn contract_value<T: DeserializeOwned>(document: &str, value: &Value) -> Result<T> {
    let valid = cruntime::check(document, value).is_ok();
    let decoded = valid.then(|| jsjson::from_value(value.clone()).ok()).flatten();
    Ok(decoded.ok_or(Code::InvalidInput)?)
}

/// The value as a list, each item what the named document of the runtime contract describes.
pub(crate) fn contract_values<T: DeserializeOwned>(document: &str, value: &Value) -> Result<Vec<T>> {
    let items = value.as_array().ok_or(Code::InvalidInput)?;
    items.iter().map(|item| contract_value(document, item)).collect()
}
