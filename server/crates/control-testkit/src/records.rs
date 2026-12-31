use jsjson::{Object, Value};

/// The value at a path of keys joined by dots, such as `conductor.id`; undefined when there is none.
pub fn at<'a>(record: &'a Object, path: &str) -> &'a Value {
    let mut keys = path.split('.');
    let first = record.member(keys.next().unwrap_or_default());
    keys.fold(first, |value, key| value.member(key))
}

/// The text at the path; empty for any other value.
pub fn text_at(record: &Object, path: &str) -> String {
    at(record, path).as_js().map(ToString::to_string).unwrap_or_default()
}

/// The whole number at the path; 0 for any other value.
pub fn number_at(record: &Object, path: &str) -> i64 {
    at(record, path).as_number().unwrap_or_default() as i64
}

/// Fails unless the record holds each of the values at its path. A null is what a record without the member holds too.
#[track_caller]
pub fn assert_holds(record: &Object, expected: &[(&str, Value)]) {
    for (path, expected) in expected {
        let held = at(record, path);
        let is_equal = held == expected || held.is_nullish() && expected.is_nullish();
        assert!(is_equal, "{path} is {held:?}, not {expected:?}, in {}", record.to_json());
    }
}
