//! The shape of a candidate: the order of its members and their defaults.

use std::collections::HashMap;
use std::sync::LazyLock;

use jsjson::{JsStr, Object, Value};

use crate::values::{items, text};

/// The shapes of the runtime contract's candidate document and of the documents it refers to, by document name: each
/// object's members in the order the contract's schemas state them, with their defaults. `shape_tests.rs` derives them from
/// the contract's documents and checks that this file is current.
///
/// A shape is null for a value without members; `{"object": [[key, shape, default?], …]}`; `{"array": shape}`;
/// `{"union": [shape, …]}`; `{"const": value}`; or `{"ref": name}`.
pub(crate) const SHAPES_JSON: &str = include_str!("../data/candidate_shape.json");

static SHAPES: LazyLock<HashMap<String, Shape>> = LazyLock::new(|| {
    let shapes = jsjson::parse(SHAPES_JSON).expect("the embedded shapes are JSON");
    let shapes = shapes.as_object().into_iter().flat_map(Object::iter);
    shapes.map(|(name, shape)| (name.to_string(), Shape::of(shape))).collect()
});

enum Shape {
    /// A value without members of its own.
    Plain,
    Constant(Value),
    Reference(String),
    List(Box<Shape>),
    Union(Vec<Shape>),
    Object(Vec<Member>),
}

struct Member {
    key: String,
    shape: Shape,
    default: Option<Value>,
}

/// A candidate the contract accepts with every object's members in the order the contract states them, and a member it
/// defaults (a change's `executable`) set when it is absent.
pub fn ordered_candidate(candidate: &Object) -> Object {
    match SHAPES.get("candidate").map(|shape| shape.applied(&candidate.into())) {
        Some(Value::Object(ordered)) => ordered,
        _ => candidate.clone(),
    }
}

impl Shape {
    fn of(shape: &Value) -> Shape {
        let Some(shape) = shape.as_object() else { return Shape::Plain };
        if let Some(name) = shape.string("ref") {
            Shape::Reference(name.to_string())
        } else if let Some(item) = shape.get("array") {
            Shape::List(Box::new(Shape::of(item)))
        } else if let Some(alternatives) = shape.array("union") {
            Shape::Union(alternatives.iter().map(Shape::of).collect())
        } else if let Some(members) = shape.array("object") {
            Shape::Object(members.iter().filter_map(Member::of).collect())
        } else {
            shape.get("const").map_or(Shape::Plain, |constant| Shape::Constant(constant.clone()))
        }
    }

    /// The shape itself, or the one it refers to.
    fn resolved(&self) -> &Shape {
        let mut shape = self;
        while let Shape::Reference(name) = shape {
            shape = SHAPES.get(name).unwrap_or(&Shape::Plain);
        }
        shape
    }

    /// The value as reading it with the contract's schema answers it.
    fn applied(&self, value: &Value) -> Value {
        match (self.resolved(), value) {
            (Shape::List(item), Value::Array(values)) => values.iter().map(|value| item.applied(value)).collect(),
            (Shape::Union(alternatives), Value::Object(object)) => match alternative(alternatives, object) {
                Some(shape) => shape.applied(value),
                None => value.clone(),
            },
            (Shape::Object(members), Value::Object(object)) => {
                let ordered =
                    members.iter().filter_map(|member| Some((member.key.as_str(), member.value_in(object)?)));
                Value::Object(ordered.collect())
            }
            _ => value.clone(),
        }
    }

    fn members(&self) -> Option<&[Member]> {
        if let Shape::Object(members) = self { Some(members) } else { None }
    }
}

impl Member {
    fn of(entry: &Value) -> Option<Member> {
        let (key, rest) = items(entry).split_first()?;
        let (shape, default) = rest.split_first()?;
        Some(Member { key: text(key), shape: Shape::of(shape), default: default.first().cloned() })
    }

    fn value_in(&self, object: &Object) -> Option<Value> {
        object.get(&self.key).map(|value| self.shape.applied(value)).or_else(|| self.default.clone())
    }

    fn is_kind(&self, kind: &Value) -> bool {
        self.key == "kind" && matches!(&self.shape, Shape::Constant(constant) if constant == kind)
    }
}

/// The alternative of a union an object reads as: the one whose constant kind it has, otherwise the first one that has
/// each of its members.
fn alternative<'a>(alternatives: &'a [Shape], object: &Object) -> Option<&'a Shape> {
    let kind = object.member("kind");
    let shapes = || alternatives.iter().map(Shape::resolved).filter(|shape| shape.members().is_some());
    let is_of_kind =
        |shape: &&Shape| shape.members().is_some_and(|members| members.iter().any(|m| m.is_kind(kind)));
    let has = |members: &[Member], key: &JsStr| members.iter().any(|member| *key == *member.key);
    let has_all =
        |shape: &&Shape| shape.members().is_some_and(|members| object.keys().all(|key| has(members, key)));
    shapes().find(is_of_kind).or_else(|| shapes().find(has_all))
}
