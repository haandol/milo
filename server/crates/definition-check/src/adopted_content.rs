use cruntime::FactoryDefinition;
use cstore::{FactoryGoal, FactorySource};
use factory::LOOP_PATH;
use jsjson::{JsStr, Object, Value};
use serde::Serialize;

/// What the observation of a valid definition checks for secret shapes: the candidate the definition yields, never its
/// operational settings (polling, concurrency, Codex time limits), which apply without one.
///
/// What the candidate inherits was checked when it was adopted, so the definition's own part decides: a factory loop
/// candidate over no active definition, or the product definition without its operational keys, with its body. The keys
/// are in the order the observation writes them, since a shape may span two values.
pub fn adopted_content(goal: FactoryGoal, definition: &FactoryDefinition, body: &JsStr) -> Object {
    match goal {
        FactoryGoal::Factory => {
            let source =
                FactorySource { path: LOOP_PATH.to_owned(), commit: "0".repeat(40), ..FactorySource::default() };
            ordered(object(&factory_loop_domain::loop_candidate(None, definition, body, source)), "", LOOP_KEYS)
        }
        FactoryGoal::Product => product_content(object(definition), body),
    }
}

fn product_content(mut definition: Object, body: &JsStr) -> Object {
    let agent = definition.delete("agent");
    let agent = agent.as_ref().and_then(Value::as_object);
    let limits = ["max_turns", "max_retry_backoff_ms"].map(|key| Some((key, agent?.get(key)?)));
    definition.delete("polling");
    // Every Codex setting is operational.
    definition.delete("codex");
    ordered(definition, "", PRODUCT_KEYS)
        .with("agent", limits.into_iter().flatten().collect::<Object>())
        .with("codex", Object::new())
        .with("body", body)
}

/// The keys of the objects at each path of a content, in their order. A path names no list positions: every object of a
/// list has the list's path.
type KeyOrder = &'static [(&'static str, &'static [&'static str])];

const SCHEDULE_KEYS: &[&str] = &["unit", "time", "timezone", "weekday", "monthDay"];

const PRODUCT_KEYS: KeyOrder = &[
    (
        "",
        &[
            "name",
            "checks",
            "requiredCi",
            "limits",
            "tracker",
            "landing",
            "preview",
            "uiTest",
            "hooks",
            "tools",
            "schedule",
            "metrics",
        ],
    ),
    ("checks", &["name", "command"]),
    ("limits", &["rounds", "activeMinutes", "tokens"]),
    ("tracker", &["writeBack", "states", "active_states", "terminal_states", "required_labels"]),
    ("tracker.states", &["ticketReviewed", "started", "review", "done"]),
    ("landing", &["enabled", "ciRetries"]),
    ("preview", &["command", "port", "routes", "readySeconds"]),
    ("uiTest", &["seed", "seedSeconds", "accounts", "login"]),
    ("uiTest.login", &["route", "username", "password", "submit", "success"]),
    ("hooks", &["after_create", "before_run", "after_run", "before_remove", "timeout_ms"]),
    ("schedule", SCHEDULE_KEYS),
    ("metrics", &["goal", "tension", "window_days"]),
];

const LOOP_KEYS: KeyOrder = &[
    (
        "",
        &[
            "name",
            "schedule",
            "limits",
            "checks",
            "agent",
            "hooks",
            "tools",
            "metrics",
            "instructions",
            "source",
            "parentId",
        ],
    ),
    ("schedule", SCHEDULE_KEYS),
    ("limits", &["rounds", "activeMs"]),
    ("checks", &["name", "command"]),
    ("agent", &["maxTurns", "retryBackoffMaxMs"]),
    ("hooks", &["afterCreate", "beforeRun", "afterRun", "beforeRemove", "timeoutMs"]),
    ("metrics", &["goal", "tension", "windowDays"]),
    ("source", &["path", "commit", "digest"]),
];

/// The object at `path` with its keys, and those of the objects within it, in `order`; a key the order does not name
/// follows those it names.
fn ordered(mut object: Object, path: &str, order: KeyOrder) -> Object {
    let named = order.iter().find(|(at, _)| *at == path).map_or(&[][..], |(_, keys)| keys);
    let first: Vec<(&str, Value)> = named.iter().filter_map(|key| Some((*key, object.delete(key)?))).collect();
    let mut result: Object = first.into_iter().collect();
    result.extend(object);
    for (key, value) in result.iter_mut() {
        let separator = if path.is_empty() { "" } else { "." };
        let path = format!("{path}{separator}{}", key.lossy());
        *value = ordered_value(std::mem::take(value), &path, order);
    }
    result
}

fn ordered_value(value: Value, path: &str, order: KeyOrder) -> Value {
    match value {
        Value::Object(object) => ordered(object, path, order).into(),
        Value::Array(items) => items.into_iter().map(|item| ordered_value(item, path, order)).collect(),
        value => value,
    }
}

/// A contract value as the JSON object it is written as.
fn object(value: &impl Serialize) -> Object {
    match jsjson::to_value(value) {
        Ok(Value::Object(object)) => object,
        _ => unreachable!("a definition is a JSON object"),
    }
}
