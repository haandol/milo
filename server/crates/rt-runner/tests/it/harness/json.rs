//! Comparisons of what the runner answers and asks by its JSON form.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn typed<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("the fixture has the type's shape")
}

/// A value as JSON carries it.
pub fn plain<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::from_str(&jsjson::encode(value).expect("the value has a JSON form")).unwrap()
}

/// The data a prompt states under a heading.
#[track_caller]
pub fn data(prompt: &str, heading: &str) -> Value {
    let (_, data) = prompt.split_once(&format!("\n\n{heading} (data):\n")).expect("the prompt has the heading");
    let mut values = serde_json::Deserializer::from_str(data).into_iter();
    values.next().expect("data follows the heading").unwrap()
}

/// Checks that the value holds what is wanted: every wanted member of an object with a matching value, and arrays of the
/// same length matched item by item.
#[track_caller]
pub fn assert_matches<T: Serialize + ?Sized>(got: &T, want: Value) {
    let got = plain(got);
    assert!(matches(&got, &want), "\n got {got}\nwant {want}");
}

fn matches(got: &Value, want: &Value) -> bool {
    match (got, want) {
        (Value::Object(got), Value::Object(want)) => {
            want.iter().all(|(name, want)| got.get(name).is_some_and(|got| matches(got, want)))
        }
        (Value::Array(got), Value::Array(want)) => {
            got.len() == want.len() && got.iter().zip(want).all(|(got, want)| matches(got, want))
        }
        _ => got == want,
    }
}
