//! JSON values as the features compare and read them.

use indexmap::IndexSet;
use jsjson::{JsStr, Object, Value};

/// The strings of a JSON list, other items left out; none for a value that is no list.
pub fn string_list(value: &Value) -> Vec<String> {
    let items = value.as_array().unwrap_or_default();
    items.iter().filter_map(Value::as_js).map(|text| text.well_formed().into_owned()).collect()
}

/// The texts without repeats, each at its first place, as `[...new Set(list)]` has them.
pub fn unique(texts: impl IntoIterator<Item = String>) -> Vec<String> {
    texts.into_iter().collect::<IndexSet<String>>().into_iter().collect()
}

/// Whether two records hold the same values, whatever the order of their members: a provider lists them as it likes. A
/// member that is undefined is as good as absent. (`==` of two values tells their order apart, as their JSON text does.)
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let held = |(key, member): (&JsStr, &Value)| {
                defined(b).any(|(other, value)| other == key && same(member, value))
            };
            defined(a).count() == defined(b).count() && defined(a).all(held)
        }
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        _ => a == b || (a.is_nullish() && b.is_nullish()),
    }
}

/// The members JSON text would show.
fn defined(object: &Object) -> impl Iterator<Item = (&JsStr, &Value)> {
    object.iter().filter(|(_, member)| !member.is_undefined())
}
