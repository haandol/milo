use std::collections::BTreeMap;

use jsjson::Value;
use schemaset::{Nullable, Record};
use serde::{Deserialize, Serialize};

use crate::roundtrip::{records_in_order, same_json};

fn json(text: &str) -> Value {
    jsjson::parse(text).unwrap()
}

#[test]
fn absent_null_and_empty_are_kept_apart() {
    for (original, written, same) in [
        (r#"{"a":1,"b":[2]}"#, r#"{"b":[2],"a":1}"#, true),
        (r#"{"a":null}"#, "{}", false),
        ("{}", r#"{"a":null}"#, false),
        (r#"{"a":[]}"#, "{}", false),
        (r#"{"a":[]}"#, r#"{"a":null}"#, false),
        (r#"{"a":{}}"#, r#"{"a":null}"#, false),
        (r#"{"a":1}"#, r#"{"a":1.5}"#, false),
        (r#"{"a":[1,2]}"#, r#"{"a":[1]}"#, false),
        (r#"{"a":[1,2]}"#, r#"{"a":[2,1]}"#, false),
    ] {
        assert_eq!(same_json(&json(original), &json(written)).is_ok(), same, "{original} as {written}");
    }
}

/// A fault names its place and what kind of value is there, never the value, which may be a person's text.
#[test]
fn a_fault_names_its_place_without_the_value() {
    let fault = same_json(&json(r#"{"a":[{"b":"secret"}]}"#), &json(r#"{"a":[{"b":1}]}"#)).unwrap_err();
    assert!(fault.to_string().starts_with("/a/0/b: ") && !fault.to_string().contains("secret"), "{fault}");
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Inner {
    tools: Record<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Ordered {
    deep: Record<Record<String>>,
    inner: Nullable<Inner>,
    list: Vec<Record<f64>>,
    sorted: BTreeMap<String, String>,
    tools: Option<Record<String>>,
}

#[test]
fn a_record_whose_keys_changed_their_order_is_found_at_any_depth() {
    let original = json(
        r#"{"tools":{"b":"1","a":"2"},"inner":{"tools":{"z":"1","y":"2"}},"list":[{"q":1,"p":2}],
            "deep":{"k":{"n":"1","m":"2"}}}"#,
    );
    let read = || jsjson::from_value::<Ordered>(original.clone()).unwrap();
    assert_eq!(records_in_order(&read(), &original), Ok(()));

    let swap = |record: &mut Record<String>| record.swap_indices(0, 1);
    let changes: [(&str, &dyn Fn(&mut Ordered)); 4] = [
        ("/tools", &|value| swap(value.tools.as_mut().unwrap())),
        ("/inner/tools", &|value| swap(&mut value.inner.get_mut().unwrap().tools)),
        ("/list/0", &|value| value.list[0].swap_indices(0, 1)),
        ("/deep/k", &|value| swap(&mut value.deep["k"])),
    ];
    for (place, change) in changes {
        let mut value = read();
        change(&mut value);
        let fault = records_in_order(&value, &original).unwrap_err().to_string();
        assert!(fault.starts_with(&format!("{place}: ")), "{place}: {fault}");
    }
}

/// A map that sorts its keys cannot keep the order of a record, so a contract type that uses one is found.
#[test]
fn a_map_that_sorts_its_keys_does_not_pass_for_a_record() {
    let original = json(r#"{"sorted":{"b":"1","a":"2"}}"#);
    let value: Ordered = jsjson::from_value(original.clone()).unwrap();
    assert!(records_in_order(&value, &original).is_err());
}
