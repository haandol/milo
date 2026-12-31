//! The enforcement of the improvement points, which the recording is older than.
//!
//! Every improvement point records how it is enforced: a batch's point takes it from its proposal when the batch starts,
//! a registered check when the proposal describes one and guidance otherwise, and the batch's request states it in its body
//! and in the point's scenario. The recorded points have none, so it is added to them here. Nothing else changes.

use std::collections::HashMap;

use jsjson::{Object, Value};

/// How the body of an improvement request begins; each of its points is a line of JSON.
const REQUEST_BODY: &str = "The recurring causes to fix, one improvement point each.";

/// How the criterion of an improvement point's scenario begins.
const POINT_CRITERION: &str = "실패 원인 ";

/// The recorded JSON with the enforcement of every improvement point in it.
pub fn with_enforcement(json: String) -> String {
    if !json.contains(r#""points""#) {
        return json;
    }
    let mut value: Value = jsjson::parse(&json).expect("recorded JSON");
    complete(&mut value);
    value.to_json()
}

/// Completes the points of every batch in the value.
fn complete(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        let enforcement = object.object_mut("improvement").map(complete_points).unwrap_or_default();
        if !enforcement.is_empty() {
            object.values_mut().for_each(|member| state_in_request(member, &enforcement));
        }
    }
    children(value).for_each(complete);
}

/// Sets the enforcement of the points that have none, and answers it by the point's id.
fn complete_points(improvement: &mut Object) -> HashMap<String, &'static str> {
    let points = improvement.get_mut("points").and_then(Value::as_array_mut).into_iter().flatten();
    let points = points.filter_map(Value::as_object_mut).filter(|point| !point.has("enforcement"));
    let completed = points.map(|point| {
        let check = point.member("proposal").member("registeredCheck").as_js();
        let is_registered = check.is_some_and(|check| !check.trim().is_empty());
        let enforcement = if is_registered { "registered" } else { "guidance" };
        point.set("enforcement", enforcement);
        (point.text("id"), enforcement)
    });
    completed.collect()
}

/// States the points' enforcement in the request that the value holds, in its body and its scenarios.
fn state_in_request(value: &mut Value, enforcement: &HashMap<String, &'static str>) {
    if let Some(text) = value.as_js().map(|text| text.lossy().into_owned()) {
        if text.starts_with(REQUEST_BODY) {
            let lines =
                text.split('\n').map(|line| stated_line(line, enforcement).unwrap_or_else(|| line.to_owned()));
            *value = lines.collect::<Vec<String>>().join("\n").into();
        }
        return;
    }
    if let Some(object) = value.as_object_mut() {
        let criterion = object.text("criterion");
        let words = enforcement.get(&object.text("id")).map(|enforcement| words(enforcement));
        if let Some(words) = words.filter(|_| criterion.starts_with(POINT_CRITERION)) {
            object.set("criterion", format!("{criterion} · 강제 방식: {words}"));
        }
    }
    children(value).for_each(|child| state_in_request(child, enforcement));
}

/// The line of a request's body with the enforcement of the point it holds; None for any other line.
fn stated_line(line: &str, enforcement: &HashMap<String, &'static str>) -> Option<String> {
    let point = jsjson::parse(line).ok()?.as_object()?.clone();
    let enforcement = *enforcement.get(&point.text("id"))?;
    Some(point.with("enforcement", enforcement).to_json())
}

/// The words a scenario states the enforcement with.
fn words(enforcement: &str) -> &'static str {
    match enforcement {
        "registered" => "등록 검사",
        "guidance" => "지침 문장",
        enforcement => panic!("no recorded proposal plans {enforcement}"),
    }
}

/// The items of an array and the members of an object; nothing of any other value.
fn children(value: &mut Value) -> impl Iterator<Item = &mut Value> {
    let (items, members) = match value {
        Value::Array(items) => (Some(items.iter_mut()), None),
        Value::Object(object) => (None, Some(object.values_mut())),
        _ => (None, None),
    };
    items.into_iter().flatten().chain(members.into_iter().flatten())
}
