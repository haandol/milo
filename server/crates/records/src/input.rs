//! The checks of the JSON a caller sends: whatever fails one is `invalid_input`.

use base::Result;
use domain::Code;
use jsjson::{JsStr, Object, Value};

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The input as an object without a key outside `allowed`.
pub fn strict_object<'a>(input: &'a Value, allowed: &[&str]) -> Result<&'a Object> {
    let object =
        input.as_object().filter(|object| object.keys().all(|key| allowed.iter().any(|name| key == *name)));
    Ok(object.ok_or(Code::InvalidInput)?)
}

/// The member as a safe integer above zero.
pub fn positive_integer(object: &Object, key: &str) -> Result<f64> {
    let number =
        object.number(key).filter(|number| *number > 0.0 && number.fract() == 0.0 && *number <= MAX_SAFE_INTEGER);
    Ok(number.ok_or(Code::InvalidInput)?)
}

/// The member as a safe integer above zero; None when the object has none.
pub fn optional_positive_integer(object: &Object, key: &str) -> Result<Option<f64>> {
    match object.member(key) {
        Value::Undefined => Ok(None),
        _ => positive_integer(object, key).map(Some),
    }
}

/// The text when there is one of `min` to `max` code points.
pub fn bounded_text(text: Option<&JsStr>, min: usize, max: usize) -> Result<&JsStr> {
    let text = text.filter(|text| (min..=max).contains(&text.code_point_count()));
    Ok(text.ok_or(Code::InvalidInput)?)
}
