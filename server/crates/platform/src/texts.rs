//! The texts inside JSON values.

use jsjson::Value;

/// Whether the predicate holds for any text of the value, object keys aside. JSON kept as bytes that cannot be read
/// counts as such a text.
pub fn any_text(value: &Value, holds: &mut impl FnMut(&str) -> bool) -> bool {
    match value {
        Value::String(text) => holds(&text.well_formed()),
        Value::Array(items) => items.iter().any(|item| any_text(item, holds)),
        Value::Object(object) => object.values().any(|member| any_text(member, holds)),
        Value::Raw(raw) => raw.parse().map_or(true, |value| any_text(&value, holds)),
        Value::Null | Value::Undefined | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// The value with every text, object keys aside, replaced by what `change` answers for it.
pub fn map_texts(value: Value, change: &mut impl FnMut(&str) -> String) -> Value {
    match value {
        Value::String(text) => change(&text.well_formed()).into(),
        Value::Array(items) => items.into_iter().map(|item| map_texts(item, change)).collect(),
        Value::Object(mut object) => {
            for member in object.values_mut() {
                *member = map_texts(std::mem::take(member), change);
            }
            object.into()
        }
        other => other,
    }
}
