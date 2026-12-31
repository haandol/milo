//! Values of nodes: what a tag makes of a collection, what an alias shares, and what a mapping's keys are called.

use std::collections::HashMap;

use jsjson::JsString;
use yaml::{Content, NodeId};

use super::source::Source;
use crate::number;
use crate::values::{Js, MAX_DEPTH, Members, Refused, ValueId, Values, size_of_text};

/// Makes the values of one document.
///
/// The functions that call each other for every level of nesting keep little on the stack: what needs more is done in
/// functions that are never inlined into them.
pub(super) struct Converter<'s, 'd> {
    source: &'s Source<'d>,
    max_alias_count: usize,
    values: Values,
    anchors: HashMap<NodeId, Anchor>,
    /// How many collections hold the node that is converted, those an alias or a merge key leads through included.
    depth: usize,
}

/// An anchored node that has a value.
struct Anchor {
    value: ValueId,
    /// How often the node is expanded, once for itself.
    expansions: usize,
    /// How much one expansion counts; zero when nothing in the node counts, or it is not known yet.
    weight: usize,
}

/// The nodes of a pair; one the text leaves out is missing.
type Pair = (Option<NodeId>, Option<NodeId>);

impl<'s, 'd> Converter<'s, 'd> {
    pub fn new(source: &'s Source<'d>, max_alias_count: usize, values: Values) -> Converter<'s, 'd> {
        Converter { source, max_alias_count, values, anchors: HashMap::new(), depth: 0 }
    }

    /// The value of the document, with all values it refers to.
    pub fn convert(mut self, root: NodeId) -> Result<(Values, ValueId), Refused> {
        let root = self.value(root)?;
        Ok((self.values, root))
    }

    fn value(&mut self, id: NodeId) -> Result<ValueId, Refused> {
        self.values.spend(1)?;
        // Mappings that merge themselves have no end.
        if self.depth > MAX_DEPTH {
            return Err(Refused);
        }
        self.depth += 1;
        let source = self.source;
        let value = match source.content(id) {
            Content::Alias { target, .. } => self.alias(*target)?,
            Content::Scalar { .. } => self.scalar(id)?,
            Content::Sequence { items, .. } => self.sequence(id, items)?,
            Content::Mapping { pairs, .. } => self.mapping(id, pairs)?,
        };
        self.depth -= 1;
        Ok(value)
    }

    /// Makes the value of a node. A collection is made before its items, which may be aliases of it.
    fn create(&mut self, id: NodeId, value: Js) -> ValueId {
        let value = self.values.push(value);
        if self.source.node(id).anchor.is_some() {
            self.anchors.insert(id, Anchor { value, expansions: 1, weight: 0 });
        }
        value
    }

    fn alias(&mut self, target: NodeId) -> Result<ValueId, Refused> {
        // The node has no value yet when it is in a set or an ordered map, whose items are not converted.
        if !self.anchors.contains_key(&target) {
            self.value(target)?;
        }
        let is_weighed = self.anchors.get(&target).is_some_and(|anchor| anchor.weight > 0);
        let weight = if is_weighed { None } else { Some(self.weight(target)?) };
        let anchor = self.anchors.get_mut(&target).ok_or(Refused)?;
        anchor.weight = weight.unwrap_or(anchor.weight);
        anchor.expansions += 1;
        if anchor.expansions.saturating_mul(anchor.weight) > self.max_alias_count {
            Err(Refused)
        } else {
            Ok(anchor.value)
        }
    }

    /// How much an expansion of the node counts: 1 for a scalar, the largest of its items for a collection, where an
    /// alias counts all expansions so far.
    fn weight(&mut self, id: NodeId) -> Result<usize, Refused> {
        let mut weight = 0;
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            self.values.spend(1)?;
            match self.source.content(id) {
                Content::Scalar { .. } => weight = weight.max(1),
                Content::Alias { target, .. } => {
                    let anchor = self.anchors.get(target);
                    let expanded = anchor.map_or(0, |anchor| anchor.expansions.saturating_mul(anchor.weight));
                    weight = weight.max(expanded);
                }
                Content::Sequence { items, .. } => pending.extend(items),
                Content::Mapping { pairs, .. } => {
                    pending.extend(pairs.iter().flat_map(|(key, value)| [key, value]))
                }
            }
        }
        Ok(weight)
    }

    #[inline(never)]
    fn scalar(&mut self, id: NodeId) -> Result<ValueId, Refused> {
        let value = self.source.scalar(self.source.node(id))?;
        self.values.spend(value.size())?;
        Ok(self.create(id, value))
    }

    fn sequence(&mut self, id: NodeId, items: &[NodeId]) -> Result<ValueId, Refused> {
        match self.source.tag(self.source.node(id)) {
            Some("!!omap") => {
                let keys = self.pairs(items)?.into_iter().filter_map(|(key, _)| key);
                if self.source.repeats_key(keys) { Err(Refused) } else { Ok(self.create(id, Js::Map)) }
            }
            Some("!!pairs") => self.list_of_pairs(id, items),
            _ => {
                // While it is made, the list is an object where a key asks for its text.
                let value = self.create(id, Js::Object(Box::default()));
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    list.push(self.value(*item)?);
                }
                self.values.replace(value, Js::List(list));
                Ok(value)
            }
        }
    }

    #[inline(never)]
    fn list_of_pairs(&mut self, id: NodeId, items: &[NodeId]) -> Result<ValueId, Refused> {
        let pairs = self.pairs(items)?;
        let value = self.create(id, Js::List(Vec::new()));
        let mut list = Vec::with_capacity(pairs.len());
        for pair in pairs {
            let mut members = Members::default();
            self.add_pair(&mut members, pair)?;
            list.push(self.values.push(Js::Object(Box::new(members))));
        }
        self.values.replace(value, Js::List(list));
        Ok(value)
    }

    /// The items of a sequence as pairs: a mapping of at most one pair, or a node that is a key without a value.
    fn pairs(&self, items: &[NodeId]) -> Result<Vec<Pair>, Refused> {
        let pair = |item: &NodeId| match self.source.content(*item) {
            Content::Mapping { pairs, .. } => match pairs.as_slice() {
                [] => Ok((None, None)),
                [(key, value)] => Ok((Some(*key), Some(*value))),
                _ => Err(Refused),
            },
            _ => Ok((Some(*item), None)),
        };
        items.iter().map(pair).collect()
    }

    fn mapping(&mut self, id: NodeId, pairs: &[(NodeId, NodeId)]) -> Result<ValueId, Refused> {
        let source = self.source;
        if source.tag(source.node(id)) == Some("!!set") {
            let is_null = |id| matches!(source.scalar(source.node(id)), Ok(Js::Null));
            return if pairs.iter().all(|(_, value)| is_null(*value)) {
                Ok(self.create(id, Js::Set))
            } else {
                Err(Refused)
            };
        }
        let value = self.create(id, Js::Object(Box::default()));
        let mut members = Members::default();
        for &(key, value) in pairs {
            self.add_pair(&mut members, (Some(key), Some(value)))?;
        }
        self.values.replace(value, Js::Object(Box::new(members)));
        Ok(value)
    }

    fn add_pair(&mut self, object: &mut Members, (key, value): Pair) -> Result<(), Refused> {
        let Some(name) = self.name_of(key)? else { return self.merge(object, value.ok_or(Refused)?) };
        let value = match value {
            Some(node) => self.value(node)?,
            None => self.values.push(Js::Null),
        };
        object.set(name, value);
        Ok(())
    }

    /// What a key is called: null the empty string, a collection its text. None for a merge key.
    #[inline(never)]
    fn name_of(&mut self, key: Option<NodeId>) -> Result<Option<JsString>, Refused> {
        let Some(node) = key else { return Ok(Some(JsString::new())) };
        let key = self.value(node)?;
        Ok(Some(match self.values.get(key) {
            Js::MergeSymbol => return Ok(None),
            Js::Null => JsString::new(),
            Js::String(text) => text.clone(),
            Js::Bool(value) => value.to_string().into(),
            Js::Number(number) => number::to_text(*number),
            _ => {
                let text = self.source.key_text(node);
                self.values.spend(size_of_text(&text))?;
                text
            }
        }))
    }

    /// Adds the members of the mappings a merge key names (a mapping, an alias of one, or a list of them) that the object
    /// lacks. The mappings are converted anew, and their aliases are not counted.
    #[inline(never)]
    fn merge(&mut self, object: &mut Members, value: NodeId) -> Result<(), Refused> {
        let source = self.source;
        let value = source.target(value);
        self.depth += 1;
        let mappings = match source.content(value) {
            Content::Sequence { items, .. } => items.as_slice(),
            _ => &[value],
        };
        for mapping in mappings {
            let Content::Mapping { pairs, .. } = source.content(source.target(*mapping)) else {
                return Err(Refused);
            };
            let mut members = Members::default();
            for &(key, value) in pairs {
                let key = self.value(key)?;
                let value = self.value(value)?;
                members.set(self.string_of(key)?, value);
            }
            for (name, value) in members {
                if !object.has(&name) {
                    object.set(name, value);
                }
            }
        }
        self.depth -= 1;
        Ok(())
    }

    /// `String(value)`.
    fn string_of(&mut self, id: ValueId) -> Result<JsString, Refused> {
        enum Part {
            Value(ValueId),
            Comma,
        }
        let mut text = JsString::new();
        let mut pending = vec![Part::Value(id)];
        while let Some(part) = pending.pop() {
            let Part::Value(id) = part else {
                text.push_str(",");
                continue;
            };
            // A list that holds itself has no end.
            self.values.spend(self.values.get(id).size())?;
            match self.values.get(id) {
                Js::Null => text.push_str("null"),
                Js::Bool(value) => text.push_str(value.to_string()),
                Js::Number(number) => text.push_str(number::to_text(*number)),
                Js::String(value) => text.push_str(value),
                Js::List(items) => {
                    for (index, &item) in items.iter().enumerate().rev() {
                        // A null in a list has no text.
                        if !matches!(self.values.get(item), Js::Null) {
                            pending.push(Part::Value(item));
                        }
                        if index > 0 {
                            pending.push(Part::Comma);
                        }
                    }
                }
                Js::MergeSymbol => text.push_str("Symbol(<<)"),
                Js::Object(_) | Js::Buffer(_) | Js::Date | Js::Set | Js::Map => text.push_str("[object Object]"),
            }
        }
        Ok(text)
    }
}
