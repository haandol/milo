//! Checks a value against what its schema states.

use std::fmt::Write;
use std::net::Ipv6Addr;

use jsjson::Value;

use crate::Set;
use crate::compile::{Check, Node, Types};

/// Where and why a value breaks a schema.
pub struct Broken {
    pub at: String,
    pub reason: String,
    /// The contract itself is at fault.
    pub contract: bool,
}

type Verdict = Result<(), Broken>;

fn broken(reason: impl Into<String>) -> Verdict {
    Err(Broken { at: String::new(), reason: reason.into(), contract: false })
}

/// The verdict on a member of the value, at its place in it.
fn within(verdict: Verdict, key: impl std::fmt::Display) -> Verdict {
    verdict.map_err(|mut broken| {
        let key = key.to_string().replace('~', "~0").replace('/', "~1");
        broken.at = format!("/{key}{}", broken.at);
        broken
    })
}

/// Reports the first thing the value breaks.
pub fn check(set: &Set, node: &Node, value: &Value) -> Verdict {
    if let Value::Raw(raw) = value {
        return match raw.parse() {
            Ok(value) => check(set, node, &value),
            Err(error) => broken(format!("not JSON: {error}")),
        };
    }
    if node.never {
        return broken("no value is allowed here");
    }
    if let Some(place) = node.reference {
        let node = set.node(place).map_err(|error| Broken {
            at: String::new(),
            reason: error.to_owned(),
            contract: true,
        })?;
        check(set, node, value)?;
    }
    if let Some(types) = node.types {
        let found = Types::of(value);
        if !types.allow(found) {
            return broken(format!("is {found}, want {types}"));
        }
    }
    if node.constant.as_ref().is_some_and(|constant| !equal(constant, value)) {
        return broken("is not the constant the contract states");
    }
    if node.choices.as_ref().is_some_and(|choices| !choices.iter().any(|choice| equal(choice, value))) {
        return broken("is none of the values the contract states");
    }
    match value {
        Value::Object(_) => object(set, node, value)?,
        Value::Array(items) => array(set, node, items)?,
        Value::String(text) => {
            if node.min_length.is_some() || node.max_length.is_some() {
                let length = text.code_point_count();
                if node.min_length.is_some_and(|least| length < least) {
                    return broken(format!(
                        "is {length} characters long, want at least {}",
                        node.min_length.unwrap_or(0)
                    ));
                }
                if node.max_length.is_some_and(|most| length > most) {
                    return broken(format!(
                        "is {length} characters long, want at most {}",
                        node.max_length.unwrap_or(0)
                    ));
                }
            }
            if node.pattern.as_ref().is_some_and(|pattern| !pattern.matches(&text.well_formed())) {
                return broken("does not match the pattern the contract states");
            }
            if node.uri && !is_uri(&text.well_formed()) {
                return broken("is not a URI");
            }
        }
        Value::Number(number) => {
            if node.minimum.is_some_and(|least| *number < least) {
                return broken(format!("is below {}", node.minimum.unwrap_or(0.0)));
            }
            if node.maximum.is_some_and(|most| *number > most) {
                return broken(format!("is above {}", node.maximum.unwrap_or(0.0)));
            }
            if node.exclusive_minimum.is_some_and(|least| *number <= least) {
                return broken(format!("is not above {}", node.exclusive_minimum.unwrap_or(0.0)));
            }
        }
        _ => {}
    }
    for all in &node.all_of {
        check(set, all, value)?;
    }
    if !node.any_of.is_empty() {
        alternatives(set, &node.any_of, value)?;
    }
    if !node.one_of.is_empty() {
        alternatives(set, &node.one_of, value)?;
        if node.one_of.iter().filter(|one| check(set, one, value).is_ok()).count() > 1 {
            return broken("is more than one of the alternatives the contract keeps apart");
        }
    }
    if node.not.as_ref().is_some_and(|not| check(set, not, value).is_ok()) {
        return broken("is what the contract excludes");
    }
    if let Some(condition) = &node.condition {
        let branch = if check(set, condition, value).is_ok() { &node.then } else { &node.otherwise };
        if let Some(branch) = branch {
            check(set, branch, value)?;
        }
    }
    for (name, rule) in &node.rules {
        let kept = match rule {
            Check::Named(rule) => rule(value),
            Check::Utf16Length => value.as_js().is_none_or(|text| {
                let units = text.length();
                node.min_length.is_none_or(|least| units >= least)
                    && node.max_length.is_none_or(|most| units <= most)
            }),
        };
        if !kept {
            return broken(format!("breaks the contract rule {name}"));
        }
    }
    Ok(())
}

/// Reports whether the value is one of the alternatives; the reason of the one that came furthest into the value says
/// the most.
fn alternatives(set: &Set, nodes: &[Node], value: &Value) -> Verdict {
    let mut deepest: Option<Broken> = None;
    for node in nodes {
        match check(set, node, value) {
            Ok(()) => return Ok(()),
            Err(broken) if broken.contract => return Err(broken),
            Err(broken) => {
                let depth = |broken: &Broken| broken.at.matches('/').count();
                if deepest.as_ref().is_none_or(|deepest| depth(&broken) > depth(deepest)) {
                    deepest = Some(broken);
                }
            }
        }
    }
    let mut found = deepest.unwrap_or(Broken { at: String::new(), reason: String::new(), contract: false });
    let _ = write!(found.reason, " (no alternative of {} fits)", nodes.len());
    Err(found)
}

fn object(set: &Set, node: &Node, value: &Value) -> Verdict {
    let Some(object) = value.as_object() else { return Ok(()) };
    if let Some(missing) = node.required.iter().find(|name| !object.has(*name)) {
        return broken(format!("has no {missing:?}"));
    }
    if node.max_properties.is_some_and(|most| object.len() > most) {
        return broken(format!("has {} members, want at most {}", object.len(), node.max_properties.unwrap_or(0)));
    }
    for (name, member) in object.iter() {
        if let Some(names) = &node.property_names {
            check(set, names, &name.into()).map_err(|mut broken| {
                broken.reason = format!("the name {}", broken.reason);
                broken
            })?;
        }
        match (node.properties.get(name), &node.additional) {
            (Some(property), _) => within(check(set, property, member), name)?,
            (None, Some(additional)) if additional.never => {
                return within(broken("the contract has no such member"), name);
            }
            (None, Some(additional)) => within(check(set, additional, member), name)?,
            (None, None) => {}
        }
    }
    Ok(())
}

fn array(set: &Set, node: &Node, items: &[Value]) -> Verdict {
    if node.min_items.is_some_and(|least| items.len() < least) {
        return broken(format!("has {} items, want at least {}", items.len(), node.min_items.unwrap_or(0)));
    }
    if node.max_items.is_some_and(|most| items.len() > most) {
        return broken(format!("has {} items, want at most {}", items.len(), node.max_items.unwrap_or(0)));
    }
    if let Some(node) = &node.items {
        for (index, item) in items.iter().enumerate() {
            within(check(set, node, item), index)?;
        }
    }
    if node.contains.as_ref().is_some_and(|node| !items.iter().any(|item| check(set, node, item).is_ok())) {
        return broken("has no item of the kind the contract requires");
    }
    Ok(())
}

/// Whether two values are the same JSON value, whatever the order of an object's members.
fn equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equal(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(key, a)| b.get(key).is_some_and(|b| equal(a, b)))
        }
        _ => a == b,
    }
}

/// Whether the text is an absolute URI. A colon in its host stands in an IPv6 address in brackets, which has no zone.
pub fn is_uri(text: &str) -> bool {
    let Ok(url) = uri::parse(text) else { return false };
    let host = url.hostname();
    let is_address = || url.host().starts_with('[') && host.parse::<Ipv6Addr>().is_ok();
    !url.scheme().is_empty() && (!host.contains(':') || is_address())
}
