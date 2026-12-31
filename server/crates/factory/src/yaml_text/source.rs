//! What single nodes mean, with the text they stand in: properties the parser drops are read from the text.

use std::collections::HashSet;
use std::sync::LazyLock;

use jsjson::JsString;
use regex::Regex;
use yaml::{Content, Documents, Node, NodeId, ScalarStyle};

use super::placeholders::Placeholders;
use super::scalar::{Notation, plain_value};
use crate::values::{Js, MAX_DEPTH, Refused};

pub(super) fn is_blank(character: &char) -> bool {
    matches!(character, ' ' | '\t')
}

/// A parsed text of one document.
pub(super) struct Source<'d> {
    documents: &'d Documents,
    pub marks: &'d Placeholders,
    /// The characters of each line.
    pub lines: Vec<Vec<char>>,
}

/// A scalar as a key, which equals another as `===` judges.
#[derive(PartialEq, Eq, Hash)]
enum Key {
    Null,
    Bool(bool),
    Number(u64),
    String(JsString),
}

impl<'d> Source<'d> {
    pub fn new(documents: &'d Documents, marks: &'d Placeholders, text: &str) -> Source<'d> {
        Source { documents, marks, lines: text.split('\n').map(|line| line.chars().collect()).collect() }
    }

    pub fn node(&self, id: NodeId) -> &'d Node {
        &self.documents[id]
    }

    pub fn content(&self, id: NodeId) -> &'d Content {
        &self.documents[id].content
    }

    /// The node an alias names; the node itself when it is no alias.
    pub fn target(&self, id: NodeId) -> NodeId {
        if let Content::Alias { target, .. } = self.content(id) { *target } else { id }
    }

    /// The tag written before a node, one of YAML's own in its short form.
    pub fn tag(&self, node: &'d Node) -> Option<&'d str> {
        node.tag.as_deref().or_else(|| self.has_non_specific_tag(node).then_some("!"))
    }

    /// Whether the properties of a node, which begin where the node does, hold the tag `!`, which the parser drops.
    fn has_non_specific_tag(&self, node: &Node) -> bool {
        let line = self.lines.get(node.line - 1).and_then(|line| line.get(node.column - 1..)).unwrap_or_default();
        let is_property = |text: &&[char]| matches!(text.first(), Some('&' | '!'));
        is_property(&line)
            && line
                .split(is_blank)
                .filter(|property| !property.is_empty())
                .take_while(is_property)
                .any(|property| property == ['!'])
    }

    /// Whether a node is a scalar of nothing, without quotes or tag.
    pub fn is_left_empty(&self, node: &'d Node) -> bool {
        matches!(&node.content, Content::Scalar { value, style: ScalarStyle::Plain } if value.is_empty())
            && self.tag(node).is_none()
    }

    /// The value of a scalar: of a plain one by the core schema's tests, of a quoted or block one its text, of a tagged
    /// one what its tag says. A tag that names no type, or one the text is not of, leaves the text.
    pub fn scalar(&self, node: &'d Node) -> Result<Js, Refused> {
        static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
            js::ascii_pattern(concat!(
                r"^([0-9]{4})-([0-9]{1,2})-([0-9]{1,2})",
                r"(?:(?:t|T|[ \t]+)([0-9]{1,2}):([0-9]{1,2}):([0-9]{1,2}(\.[0-9]+)?)",
                r"(?:[ \t]*(Z|[-+][012]?[0-9](?::[0-9]{2})?))?)?$",
            ))
        });
        let Content::Scalar { value, style } = &node.content else { return Err(Refused) };
        let text = self.marks.reveal(value);
        let notation = || Notation::of(&text);
        let typed = match self.tag(node) {
            None if *style == ScalarStyle::Plain => return Ok(plain_value(text)),
            Some("!!null") => notation().filter(|notation| *notation == Notation::Null),
            Some("!!bool") => notation().filter(|notation| matches!(notation, Notation::Bool(_))),
            Some("!!int") => notation().filter(|notation| notation.is_integer()),
            Some("!!float") => notation().filter(|notation| notation.is_float()),
            Some("!!merge") => return Ok(Js::MergeSymbol),
            Some("!!binary") => return Ok(Js::Buffer(js::decode_base64(text.as_bytes()))),
            Some("!!timestamp") if TIMESTAMP.is_match(&text.well_formed()) => return Ok(Js::Date),
            Some("!!timestamp") => return Err(Refused),
            _ => None,
        };
        Ok(typed.map_or(Js::String(text), Notation::value))
    }

    /// Judges a document before any value is made: a repeated key, an alias that names no anchor, collections nested too
    /// deep and layouts that are not read are refused.
    pub fn check(&self, root: NodeId) -> Result<(), Refused> {
        let mut pending = vec![(root, 0)];
        while let Some((id, depth)) = pending.pop() {
            if depth > MAX_DEPTH {
                return Err(Refused);
            }
            let node = self.node(id);
            match &node.content {
                Content::Scalar { .. } => {}
                Content::Alias { name, .. } => {
                    // A colon right behind an alias is part of its name, which then names no anchor.
                    let line = self.lines.get(node.line - 1);
                    if line.and_then(|line| line.get(node.column + name.chars().count())) == Some(&':') {
                        return Err(Refused);
                    }
                }
                Content::Sequence { items, .. } => pending.extend(items.iter().map(|item| (*item, depth + 1))),
                Content::Mapping { pairs, flow } => {
                    if self.repeats_key(pairs.iter().map(|(key, _)| *key))
                        || !flow
                            && (1..pairs.len())
                                .any(|index| self.refuses_flow_key(pairs[index - 1].1, pairs[index].0))
                    {
                        return Err(Refused);
                    }
                    pending.extend(pairs.iter().flat_map(|(key, value)| [(*key, depth + 1), (*value, depth + 1)]));
                }
            }
        }
        if self.is_indented(root) { Ok(()) } else { Err(Refused) }
    }

    /// Whether two of the keys are scalars of the same value. Collections are never the same key.
    pub fn repeats_key(&self, keys: impl Iterator<Item = NodeId>) -> bool {
        let mut known = HashSet::new();
        keys.filter_map(|key| self.key(self.node(key))).any(|key| !known.insert(key))
    }

    /// The value of a scalar as a key; None for one that equals no other.
    fn key(&self, node: &'d Node) -> Option<Key> {
        match self.scalar(node).ok()? {
            Js::Null => Some(Key::Null),
            Js::Bool(value) => Some(Key::Bool(value)),
            Js::Number(number) if number.is_nan() => None,
            // The sum turns -0 into 0.
            Js::Number(number) => Some(Key::Number((number + 0.0).to_bits())),
            Js::String(text) => Some(Key::String(text)),
            _ => None,
        }
    }
}
