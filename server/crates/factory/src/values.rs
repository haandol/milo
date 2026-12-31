//! JavaScript values as a YAML text gives them.
//!
//! An alias is the anchored value itself, so values are shared and a list can hold itself. A text of a few hundred bytes
//! can so describe a value of 10^12 parts when it is written out. The values therefore stay in one place and refer to
//! each other by id, and only what is needed is written out, up to a bound ([`Values::to_value`]).

use indexmap::IndexMap;
use jsjson::{JsStr, JsString, Value};

/// How deep collections nest at most in what is read: the depth to which the recorded reader always reads.
pub(crate) const MAX_DEPTH: usize = 1000;

/// How much a text may make beyond its own size by repeating parts of itself, through aliases, merge keys and
/// collections as keys. No text that a person writes comes near it.
const REPETITION: usize = 1_000_000;

/// Why a text is not read: it is no YAML, or repeating parts of itself makes it larger than the bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused;

/// The values read from one text and those made from them.
pub(crate) struct Values {
    values: Vec<Js>,
    limit: usize,
    spent: usize,
}

/// A value of the [`Values`] that gave the id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ValueId(usize);

#[derive(Clone, Debug)]
pub(crate) enum Js {
    Null,
    Bool(bool),
    Number(f64),
    String(JsString),
    List(Vec<ValueId>),
    Object(Box<Members>),
    /// What the tag `!!binary` makes: an object whose own members are its bytes by index.
    Buffer(Vec<u8>),
    /// What the tags `!!timestamp`, `!!set` and `!!omap` make: objects without members of their own.
    Date,
    Set,
    Map,
    /// The symbol a scalar with the tag `!!merge` is.
    MergeSymbol,
}

impl Values {
    /// Room for the values of a text of so many bytes.
    pub fn of_text(size: usize) -> Values {
        Values { values: Vec::new(), limit: size.saturating_add(REPETITION), spent: 0 }
    }

    pub fn push(&mut self, value: Js) -> ValueId {
        self.values.push(value);
        ValueId(self.values.len() - 1)
    }

    pub fn replace(&mut self, id: ValueId, value: Js) {
        self.values[id.0] = value;
    }

    pub fn get(&self, id: ValueId) -> &Js {
        &self.values[id.0]
    }

    /// Accounts for making or going through `amount` more parts. The parts of the text itself never use up the limit.
    pub fn spend(&mut self, amount: usize) -> Result<(), Refused> {
        self.spent = self.spent.saturating_add(amount);
        if self.spent <= self.limit { Ok(()) } else { Err(Refused) }
    }

    pub fn string(&self, id: ValueId) -> Option<&JsStr> {
        if let Js::String(text) = self.get(id) { Some(text) } else { None }
    }

    pub fn number(&self, id: ValueId) -> Option<f64> {
        if let Js::Number(number) = self.get(id) { Some(*number) } else { None }
    }

    pub fn list(&self, id: ValueId) -> Option<&[ValueId]> {
        if let Js::List(items) = self.get(id) { Some(items) } else { None }
    }

    /// The members of a plain object.
    pub fn object(&self, id: ValueId) -> Option<&Members> {
        if let Js::Object(members) = self.get(id) { Some(members) } else { None }
    }

    /// `{...value}` of a value that `typeof` calls an object and that is no list, a buffer or a date included; None for
    /// every other value.
    pub fn spread(&mut self, id: ValueId) -> Option<Members> {
        match self.get(id) {
            Js::Object(members) => Some((**members).clone()),
            Js::Buffer(bytes) => {
                let bytes = bytes.clone();
                let member = |(index, byte): (usize, u8)| {
                    (JsString::from(index.to_string()), self.push(Js::Number(f64::from(byte))))
                };
                Some(bytes.into_iter().enumerate().map(member).collect())
            }
            Js::Date | Js::Set | Js::Map => Some(Members::default()),
            _ => None,
        }
    }

    /// How many keys `Object.keys` finds in a list or an object; None for a value that is neither.
    pub fn key_count(&self, id: ValueId) -> Option<usize> {
        match self.get(id) {
            Js::List(items) => Some(items.len()),
            Js::Object(members) => Some(members.len()),
            Js::Buffer(bytes) => Some(bytes.len()),
            Js::Date | Js::Set | Js::Map => Some(0),
            _ => None,
        }
    }

    /// The value written out in JSON types: an object that is no plain one as its own members, a symbol as undefined.
    /// None when it nests deeper than [`MAX_DEPTH`], as a list that holds itself does, or is larger than the limit.
    pub fn to_value(&self, id: ValueId) -> Option<Value> {
        enum Step<'v> {
            Write { id: ValueId, depth: usize },
            // Take the last values written as the items of a list or the values of an object.
            List(usize),
            Object(&'v Members),
        }
        let mut left = self.limit;
        let mut written = Vec::new();
        let mut pending = vec![Step::Write { id, depth: 0 }];
        while let Some(step) = pending.pop() {
            let value = match step {
                Step::List(length) => Value::Array(written.split_off(written.len() - length)),
                Step::Object(members) => {
                    let values = written.split_off(written.len() - members.len());
                    Value::Object(members.iter().map(|(key, _)| key.clone()).zip(values).collect())
                }
                Step::Write { depth, .. } if depth > MAX_DEPTH => return None,
                Step::Write { id, depth } => {
                    let value = self.get(id);
                    left = left.checked_sub(value.size())?;
                    let part = |id: &ValueId| Step::Write { id: *id, depth: depth + 1 };
                    match value {
                        Js::Null => Value::Null,
                        Js::Bool(value) => Value::Bool(*value),
                        Js::Number(value) => Value::Number(*value),
                        Js::String(value) => value.into(),
                        Js::List(items) => {
                            pending.push(Step::List(items.len()));
                            pending.extend(items.iter().rev().map(part));
                            continue;
                        }
                        Js::Object(members) => {
                            pending.push(Step::Object(members));
                            pending.extend(members.iter().rev().map(|(_, value)| part(value)));
                            continue;
                        }
                        Js::Buffer(bytes) => {
                            let members = bytes.iter().enumerate().map(|(index, byte)| (index.to_string(), *byte));
                            Value::Object(members.collect())
                        }
                        Js::Date | Js::Set | Js::Map => Value::Object(jsjson::Object::new()),
                        Js::MergeSymbol => Value::Undefined,
                    }
                }
            };
            written.push(value);
        }
        written.pop()
    }
}

impl Js {
    /// How many parts the value adds to the one it is, which the limit counts: its items, and those of a text by its
    /// length, so that the limit is one of memory too.
    pub fn size(&self) -> usize {
        match self {
            Js::String(text) => size_of_text(text),
            Js::List(items) => items.len(),
            Js::Object(members) => members.len(),
            Js::Buffer(bytes) => bytes.len(),
            _ => 0,
        }
    }
}

pub(crate) fn size_of_text(text: &JsStr) -> usize {
    text.byte_len() / 32
}

/// The members of an object, in JavaScript's property order: the keys that are array indices first, ascending, then the
/// others in the order they were first set.
#[derive(Clone, Debug, Default)]
pub(crate) struct Members {
    members: IndexMap<JsString, ValueId>,
    /// How many of the first members have a key that is an array index.
    indices: usize,
}

impl Members {
    /// Sets the key's value; a key the object has keeps its place.
    pub fn set(&mut self, key: impl Into<JsString>, value: ValueId) {
        let key = key.into();
        match array_index(&key) {
            Some(index) if !self.has(&key) => {
                let indices = &self.members.as_slice()[..self.indices];
                let place =
                    indices.partition_point(|other, _| array_index(other).is_some_and(|other| other < index));
                self.members.shift_insert(place, key, value);
                self.indices += 1;
            }
            _ => {
                self.members.insert(key, value);
            }
        }
    }

    pub fn delete(&mut self, key: impl AsRef<JsStr>) {
        if let Some((place, ..)) = self.members.shift_remove_full(key.as_ref())
            && place < self.indices
        {
            self.indices -= 1;
        }
    }

    pub fn get(&self, key: impl AsRef<JsStr>) -> Option<ValueId> {
        self.members.get(key.as_ref()).copied()
    }

    pub fn has(&self, key: impl AsRef<JsStr>) -> bool {
        self.members.contains_key(key.as_ref())
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&JsString, &ValueId)> {
        self.members.iter()
    }
}

impl<K: Into<JsString>> FromIterator<(K, ValueId)> for Members {
    fn from_iter<I: IntoIterator<Item = (K, ValueId)>>(members: I) -> Members {
        let mut object = Members::default();
        for (key, value) in members {
            object.set(key, value);
        }
        object
    }
}

impl IntoIterator for Members {
    type Item = (JsString, ValueId);
    type IntoIter = indexmap::map::IntoIter<JsString, ValueId>;
    fn into_iter(self) -> Self::IntoIter {
        self.members.into_iter()
    }
}

/// The key as a canonical array index, 0 to 2^32-2.
fn array_index(key: &JsStr) -> Option<u32> {
    match key.as_bytes() {
        [b'0'] => Some(0),
        [b'1'..=b'9', rest @ ..] if rest.iter().all(u8::is_ascii_digit) => {
            key.to_str()?.parse().ok().filter(|index| *index != u32::MAX)
        }
        _ => None,
    }
}
