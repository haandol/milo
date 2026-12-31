//! JSON values as the review rules compare, order and collect them.

use std::cmp::Ordering;

use indexmap::IndexMap;
use jsjson::{Object, Value};

/// Orders records by the time they were created, then by id: the order review targets keep their sessions, pull requests
/// and feedback in.
pub(crate) fn by_creation(a: &Object, b: &Object) -> Ordering {
    let created = |record: &Object| record.number("createdAt").unwrap_or_default();
    let ids = || js::locale_compare(js::string(a.member("id")), js::string(b.member("id")));
    created(a).partial_cmp(&created(b)).unwrap_or(Ordering::Equal).then_with(ids)
}

/// The value, or the other one when it is null or absent.
pub(crate) fn or<'a>(value: &'a Value, other: &'a Value) -> &'a Value {
    if value.is_nullish() { other } else { value }
}

pub(crate) fn is_text(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| *value == *text)
}

/// The items of a JSON list; none for a value that is no list.
pub(crate) fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_default()
}

/// The ids of the records of a JSON list.
pub(crate) fn ids(records: &[Value]) -> impl Iterator<Item = &Value> {
    records.iter().map(|record| record.member("id"))
}

/// A set of JSON values in the order they were first added.
#[derive(Default)]
pub(crate) struct ValueSet(IndexMap<String, Value>);

impl ValueSet {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn insert(&mut self, value: &Value) {
        self.0.entry(value_key(value)).or_insert_with(|| value.clone());
    }

    pub(crate) fn has(&self, value: &Value) -> bool {
        self.0.contains_key(&value_key(value))
    }

    /// Whether every item of the JSON list is in the set.
    pub(crate) fn has_all(&self, list: &Value) -> bool {
        items(list).iter().all(|item| self.has(item))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Value> {
        self.0.values()
    }

    pub(crate) fn into_list(self) -> Vec<Value> {
        self.0.into_values().collect()
    }
}

impl<'a> FromIterator<&'a Value> for ValueSet {
    fn from_iter<T: IntoIterator<Item = &'a Value>>(values: T) -> ValueSet {
        let mut set = ValueSet::default();
        set.extend(values);
        set
    }
}

impl<'a> Extend<&'a Value> for ValueSet {
    fn extend<T: IntoIterator<Item = &'a Value>>(&mut self, values: T) {
        values.into_iter().for_each(|value| self.insert(value));
    }
}

/// The text a value is told apart by. It is written inside a list, where an absent value has JSON too.
pub(crate) fn value_key(value: &Value) -> String {
    Value::from([value]).to_json()
}
