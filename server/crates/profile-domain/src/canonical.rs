use jsjson::{JsStr, Object, Value};

/// The JSON of a value with the keys of every object sorted by their UTF-16 code units, so equal content reads the same
/// whatever its key order. Keys that are array indices come first in ascending order, as in every JavaScript object.
pub fn canonical(value: &Value) -> String {
    with_sorted_keys(value).to_json()
}

fn with_sorted_keys(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(with_sorted_keys).collect(),
        Value::Object(object) => {
            let mut keys: Vec<&JsStr> = object.keys().collect();
            js::sort_utf16(&mut keys);
            keys.into_iter().map(|key| (key, with_sorted_keys(object.member(key)))).collect::<Object>().into()
        }
        _ => value.clone(),
    }
}
