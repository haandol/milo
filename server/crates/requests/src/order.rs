//! The order of what depends on each other, and equality without order.

use std::collections::HashMap;

use jsjson::{JsStr, JsString, Object, Value};

/// The keys with each after the ones it depends on, otherwise in the order given; None when some depend on each other
/// in a cycle. A dependency that is none of the keys counts for nothing.
pub(crate) fn dependency_order<'a>(
    keys: impl IntoIterator<Item = &'a str>,
    dependencies: &HashMap<&'a str, &'a [String]>,
) -> Option<Vec<&'a str>> {
    let mut visit = Visit { dependencies, states: HashMap::new(), ordered: Vec::new() };
    keys.into_iter().all(|key| visit.visit(key)).then_some(visit.ordered)
}

struct Visit<'a, 'b> {
    dependencies: &'b HashMap<&'a str, &'a [String]>,
    /// Whether everything a visited key depends on is ordered; until then the key is being visited.
    states: HashMap<&'a str, bool>,
    ordered: Vec<&'a str>,
}

impl<'a> Visit<'a, '_> {
    /// Orders the key after everything it depends on; false when that includes the key itself.
    fn visit(&mut self, key: &'a str) -> bool {
        if let Some(is_done) = self.states.get(key) {
            return *is_done;
        }
        let Some(dependencies) = self.dependencies.get(key) else { return true };
        self.states.insert(key, false);
        if !dependencies.iter().all(|dependency| self.visit(dependency)) {
            return false;
        }
        self.states.insert(key, true);
        self.ordered.push(key);
        true
    }
}

/// The value in an order of its own, so the order things were selected in carries no meaning: an object's members by
/// their keys and a list's items by their JSON, both in the root collation and stably. Texts stay exactly as they are.
pub(crate) fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let mut items: Vec<(String, Value)> = items
                .iter()
                .map(|item| {
                    let item = canonical(item);
                    (json(&item), item)
                })
                .collect();
            items.sort_by(|(a, _), (b, _)| js::locale_compare(a, b));
            items.into_iter().map(|(_, item)| item).collect()
        }
        Value::Object(object) => canonical_object(object).into(),
        other => other.clone(),
    }
}

fn canonical_object(object: &Object) -> Object {
    let mut members: Vec<(&JsStr, &Value)> = object.iter().collect();
    members.sort_by(|(a, _), (b, _)| js::locale_compare(a, b));
    members.into_iter().map(|(key, member)| (JsString::from(key), canonical(member))).collect()
}

/// Whether two values are equal once the order they were selected in is ignored; undefined is as good as null.
pub(crate) fn same_selection(a: &Value, b: &Value) -> bool {
    json(&canonical(a)) == json(&canonical(b))
}

fn json(value: &Value) -> String {
    if value.is_undefined() { Value::Null.to_json() } else { value.to_json() }
}
