//! `testdata/corpus.json` holds what the recorded parser judged for every definition the repository's tests and plugin
//! held and for generated edge cases.

use cstore::{FactoryGoal, ProfileFactory};
use factory::{POLL_MS, definition_parts, effective_operations};
use jsjson::{JsStr, JsString, Object, Value};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::judged;

/// Cases that are judged otherwise than they were recorded.
const DIVERGENCES: [&str; 10] = [
    // A compact explicit key (`? k: v`) followed by lines at the key's indentation, which libyaml refuses.
    "random 62 [factory]",
    "random 787 [product]",
    "random 1566 [factory]",
    "random 1611 [product]",
    "random 1761 [product]",
    "random 2206 [factory]",
    // A tab before the document's flow collection, too.
    "random 1127 [product]",
    // A line of only a tab behind an indented top-level block scalar, too.
    "random 2229 [product]",
    // A line `: value` indented past the mapping it belongs to, too.
    "random 2480 [factory]",
    // The time zone data holds no SystemV zone, so a schedule in one is refused.
    r#"schedule zone "SystemV/EST5" [factory]"#,
];

/// Cases, for either goal, whose name holds a lone surrogate. The contract's text cannot hold one and has U+FFFD in its
/// place.
const LONE_SURROGATE_NAMES: [&str; 6] = [
    "lone surrogate in a value",
    "lone surrogate escape",
    "YAML: surrogate escapes reversed",
    "YAML: high surrogate escape then letter",
    "YAML: low surrogate escape alone",
    "YAML: surrogate escape with long escape",
];

#[test]
fn every_recorded_definition_is_judged_as_it_was_recorded() {
    let recorded = jsjson::parse(include_str!("../../testdata/corpus.json")).expect("the recording is JSON");
    let inherited = recorded.member("inherited").clone();
    let inherited: ProfileFactory = jsjson::from_value(inherited).expect("settings of a profile");
    let cases = recorded.member("cases").as_array().expect("a list of cases");
    assert!(cases.len() >= 5000, "{} cases", cases.len());
    let mut problems = Vec::new();
    let mut lone_surrogates = Vec::new();
    for case in cases.iter().filter_map(Value::as_object) {
        let name = case.text("name");
        if case.member("definition").member("name").as_js().is_some_and(JsStr::has_lone_surrogate) {
            lone_surrogates.push(name.clone());
        }
        let differences = differences(case, &inherited);
        if DIVERGENCES.contains(&&*name) {
            if differences.is_empty() {
                problems.push(format!("{name}: agrees now, so it is no divergence"));
            }
        } else if !differences.is_empty() {
            problems.push(format!("{name}:\n  {}", differences.join("\n  ")));
        }
    }
    assert!(problems.is_empty(), "{} cases:\n{}", problems.len(), problems[..problems.len().min(40)].join("\n"));
    lone_surrogates.sort_unstable();
    let mut expected: Vec<_> = LONE_SURROGATE_NAMES
        .iter()
        .flat_map(|name| ["product", "factory"].map(|goal| format!("{name} [{goal}]")))
        .collect();
    expected.sort_unstable();
    assert_eq!(lone_surrogates, expected);
}

/// How a case is judged otherwise than it was recorded.
fn differences(case: &Object, inherited: &ProfileFactory) -> Vec<String> {
    let mut case = with_current_poll_bounds(case.clone());
    replace_lone_surrogates(&mut case);
    let text = case.string("text").expect("a text");
    let mut differences = Vec::new();
    if let Some(bytes) = case.string("bytes")
        && *text != *jsjson::decode_utf8(&js::decode_base64(bytes.as_bytes()))
    {
        differences.push("the bytes hold another text".to_owned());
    }
    let mut compare = |label: &str, value: Value| {
        let shown = |value: &Value| if value.is_undefined() { "nothing".to_owned() } else { value.to_json() };
        let (value, recorded) = (shown(&value), shown(case.member(label)));
        if value != recorded {
            differences.push(format!("{label} {value:.400}\n    recorded {recorded:.400}"));
        }
    };
    let goal = FactoryGoal::parse(&case.text("goal")).expect("a goal");
    let parsed = match judged(text, goal) {
        Ok(parsed) => parsed,
        Err(problems) => {
            compare("problems", problems.into());
            return differences;
        }
    };
    compare("problems", Value::Undefined);
    compare("definition", in_order_of(case.member("definition"), &parsed.definition));
    if case.has("body") {
        compare("body", (&parsed.body).into());
    }
    if case.has("bodyDigest") {
        compare("bodyDigest", hex::encode(Sha256::digest(parsed.body.well_formed().as_bytes())).into());
    }
    compare("ignored", parsed.ignored.iter().map(Value::from).collect());
    compare("adjusted", in_order_of(case.member("adjusted"), &parsed.adjusted));
    let (operations, settings) = definition_parts(&parsed.definition, &ProfileFactory::default());
    compare("operations", in_order_of(case.member("operations"), &operations));
    compare("settings", without_missing_preview_parts(in_order_of(case.member("settings"), &settings)));
    let (_, settings) = definition_parts(&parsed.definition, inherited);
    compare(
        "inheritedSettings",
        without_missing_preview_parts(in_order_of(case.member("inheritedSettings"), &settings)),
    );
    let effective = [10.0, 50.0].map(|concurrency| effective_operations(Some(&operations), concurrency));
    compare("effective", in_order_of(case.member("effective"), &effective.to_vec()));
    differences
}

/// A contract value as JSON, with the members of each object in the order of the recording. The order of the members of a
/// record stays, since it carries meaning.
fn in_order_of(recorded: &Value, value: &impl Serialize) -> Value {
    const RECORDS: [&str; 3] = ["tools", "max_concurrent_agents_by_state", "maxConcurrentByState"];
    fn ordered(recorded: &Value, value: Value, is_record: bool) -> Value {
        match value {
            Value::Object(object) => {
                let mut members: Vec<(JsString, Value)> = object.into_iter().collect();
                if let Some(recorded) = recorded.as_object().filter(|_| !is_record) {
                    let place =
                        |key: &JsString| recorded.keys().position(|other| other == &**key).unwrap_or(usize::MAX);
                    members.sort_by_key(|(key, _)| place(key));
                }
                let member = |(key, value): (JsString, Value)| {
                    let is_record = RECORDS.iter().any(|record| key == *record);
                    let value = ordered(recorded.member(&key), value, is_record);
                    (key, value)
                };
                Value::Object(members.into_iter().map(member).collect())
            }
            Value::Array(items) => {
                let recorded = recorded.as_array().unwrap_or_default();
                let recorded = recorded.iter().chain(std::iter::repeat(&Value::Undefined));
                items.into_iter().zip(recorded).map(|(item, recorded)| ordered(recorded, item, false)).collect()
            }
            value => value,
        }
    }
    ordered(recorded, jsjson::to_value(value).expect("a contract value is JSON"), false)
}

/// The settings without the parts an incomplete preview lacks, which the contract's type gives as nothing and zero.
fn without_missing_preview_parts(mut settings: Value) -> Value {
    let preview = settings.as_object_mut().and_then(|settings| settings.object_mut("preview"));
    if let Some(preview) = preview {
        preview
            .retain(|_, value| !(value.as_array().is_some_and(<[_]>::is_empty) || value.as_number() == Some(0.0)));
    }
    settings
}

fn replace_lone_surrogates(case: &mut Object) {
    let name = case.object("definition").and_then(|definition| definition.string("name"));
    if let Some(name) = name.map(|name| name.well_formed().into_owned())
        && let Some(definition) = case.object_mut("definition")
    {
        definition.set("name", name);
    }
}

/// The recording as the bounds of the polling interval that hold now change it. It was made with a range from 10 seconds
/// and a default of 30, so an interval below the bound is now moved to it and reported, first of all, and the effective
/// operations fall back to it.
fn with_current_poll_bounds(mut case: Object) -> Object {
    let bound = POLL_MS.min as f64;
    let raise = |object: Option<&mut Object>, key: &str| {
        let Some(object) = object else { return false };
        let is_below = object.number(key).is_some_and(|interval| interval < bound);
        if is_below {
            object.set(key, bound);
        }
        is_below
    };
    let polling = case.object_mut("definition").and_then(|definition| definition.object_mut("polling"));
    let is_moved = raise(polling, "interval_ms");
    raise(case.object_mut("operations"), "pollIntervalMs");
    for effective in case.get_mut("effective").and_then(Value::as_array_mut).into_iter().flatten() {
        raise(effective.as_object_mut(), "pollIntervalMs");
    }
    if let Some(adjusted) = case.get_mut("adjusted").and_then(Value::as_array_mut).filter(|_| is_moved) {
        adjusted
            .retain(|adjustment| adjustment.member("key").as_js().is_none_or(|key| key != "polling.interval_ms"));
        adjusted.insert(0, Object::new().with("key", "polling.interval_ms").with("value", bound).into());
    }
    case
}
