use jsjson::{JsString, Object, Value, format_number, from_utf16};

/// What `Object.values` gives for a JSON value: an object's values in property order, an array's elements, a
/// string's UTF-16 code units, and nothing for a number, a boolean or null.
pub fn object_values(value: &Value) -> Vec<Value> {
    match value {
        Value::Object(object) => object.values().cloned().collect(),
        Value::Array(items) => items.clone(),
        Value::String(text) => text.to_utf16().into_iter().map(|unit| from_utf16(&[unit]).into()).collect(),
        _ => Vec::new(),
    }
}

/// JavaScript's `===` between JSON values. An object is equal only to itself, that is to the same place in memory,
/// and a list never compares equal here.
pub fn strict_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) | (Value::Undefined, Value::Undefined) => true,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Object(a), Value::Object(b)) => std::ptr::eq::<Object>(a, b),
        _ => false,
    }
}

/// Converts a JSON value as JavaScript's `String(value)` does: NaN and the infinities by name, an array as its
/// elements joined with commas (null and undefined as nothing), an object as `[object Object]`.
pub fn string(value: &Value) -> JsString {
    match value {
        Value::Null => "null".into(),
        Value::Undefined => "undefined".into(),
        Value::Bool(value) => value.to_string().into(),
        Value::Number(value) if value.is_nan() => "NaN".into(),
        Value::Number(value) if value.is_infinite() => if *value > 0.0 { "Infinity" } else { "-Infinity" }.into(),
        Value::Number(value) => format_number(*value).into(),
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let mut out = JsString::new();
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",");
                }
                if !item.is_nullish() {
                    out.push_str(string(item));
                }
            }
            out
        }
        Value::Object(_) | Value::Raw(_) => "[object Object]".into(),
    }
}

/// `Math.min`: NaN when either is, and -0 below 0. `f64::min` answers the other number instead.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a.total_cmp(&b).is_le() { a } else { b }
}

/// `Math.max`: NaN when either is, and 0 above -0. `f64::max` answers the other number instead.
pub fn max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        return f64::NAN;
    }
    if a.total_cmp(&b).is_ge() { a } else { b }
}

/// Sorts in place by an order that may contradict itself, such as one over NaN: equal items keep their order, and
/// `less` only decides. `slice::sort_by` may panic on such an order.
pub fn stable_sort<T>(items: &mut [T], mut less: impl FnMut(&T, &T) -> bool) {
    for end in 1..items.len() {
        let mut place = end;
        while place > 0 && less(&items[end], &items[place - 1]) {
            place -= 1;
        }
        items[place..=end].rotate_right(1);
    }
}
