//! Removes what a contract does not know.

use jsjson::{Object, Value};

use crate::Set;
use crate::compile::{Node, Types};

impl Set {
    /// Removes from the value, in place and at any depth, the members the named document does not know, and answers
    /// whether it removed any. A value that breaks the document in another way keeps that fault.
    ///
    /// The documents it reads use `$ref`, `anyOf`, `oneOf`, `properties`, `additionalProperties` and `items`; an object
    /// member the schema states no rule for is unknown only where `additionalProperties` is false. Of an `anyOf` the
    /// alternative the value is counts, and of a `oneOf` every one: a member any of them names stays, and a value that
    /// mixes two of them is refused as before.
    pub fn prune(&self, name: &str, value: &mut Value) -> bool {
        self.place(name).and_then(|place| self.node(place).ok()).is_some_and(|node| self.walk(node, value))
    }

    fn walk(&self, node: &Node, value: &mut Value) -> bool {
        if let Some(place) = node.reference {
            return self.node(place).is_ok_and(|node| self.walk(node, value));
        }
        if !node.any_of.is_empty() {
            return self.branch(&node.any_of, value).is_some_and(|node| self.walk(node, value));
        }
        if !node.one_of.is_empty() {
            return self.walk_shared(&node.one_of, value);
        }
        let mut changed = false;
        match value {
            Value::Object(object) => object.retain(|name, member| {
                match (node.properties.get(name), &node.additional) {
                    (Some(property), _) => changed |= self.walk(property, member),
                    (None, Some(additional)) if additional.never => {
                        changed = true;
                        return false;
                    }
                    (None, Some(additional)) => changed |= self.walk(additional, member),
                    (None, None) => {}
                }
                true
            }),
            Value::Array(items) => {
                if let Some(node) = &node.items {
                    for item in items {
                        changed |= self.walk(node, item);
                    }
                }
            }
            _ => {}
        }
        changed
    }

    /// Removes the members none of the alternatives, objects without unknown members, names.
    fn walk_shared(&self, nodes: &[Node], value: &mut Value) -> bool {
        let Some(object) = value.as_object_mut() else { return false };
        let alternatives: Vec<&Node> = self.resolved(nodes).collect();
        let mut changed = false;
        object.retain(|name, member| {
            let property = alternatives.iter().find_map(|node| node.properties.get(name));
            changed |= property.is_none_or(|property| self.walk(property, member));
            property.is_some()
        });
        changed
    }

    /// The first of the alternatives the value can be: of its type and, for an object, with a discriminator such as
    /// `kind` that names it.
    fn branch<'a>(&'a self, nodes: &'a [Node], value: &Value) -> Option<&'a Node> {
        self.resolved(nodes).find(|node| admits(node, value))
    }

    /// The schemas with each reference followed.
    fn resolved<'a>(&'a self, nodes: &'a [Node]) -> impl Iterator<Item = &'a Node> {
        nodes.iter().filter_map(|mut node| {
            while let Some(place) = node.reference {
                node = self.node(place).ok()?;
            }
            Some(node)
        })
    }
}

/// Whether the value is of the schema's type and, for an object, holds its constant members and no value the choices of
/// a member leave out. A schema without a type (a nested `anyOf`) admits any value.
fn admits(node: &Node, value: &Value) -> bool {
    let holds = |object: &Object| {
        node.properties.iter().all(|(name, property)| {
            match (&property.constant, &property.choices, object.get(name)) {
                (Some(constant), _, member) => member == Some(constant),
                (None, Some(choices), Some(member)) => choices.contains(member),
                _ => true,
            }
        })
    };
    node.types.is_none_or(|types| types.allow(Types::of(value))) && value.as_object().is_none_or(holds)
}
