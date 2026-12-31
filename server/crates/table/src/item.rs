//! Items, their keys and their values.

use std::collections::HashMap;

use aws_sdk_dynamodb::types::AttributeValue;
use base::Result;
use domain::{Code, ensure};

use crate::name::{PARTITION_KEY, PROJECT, SORT_KEY};

const MAX_PARTITION_KEY_BYTES: usize = 2048;
const MAX_SORT_KEY_BYTES: usize = 1024;

/// Names one item.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub partition: String,
    pub sort: String,
}

/// The partitions that hold several items.
pub mod partition {
    pub fn documents(kind: &str) -> String {
        format!("doc#{kind}")
    }

    pub fn revisions(kind: &str, id: &str) -> String {
        format!("rev#{kind}#{id}")
    }

    pub fn audit(project: &str) -> String {
        format!("audit#{project}")
    }

    pub fn secrets(project: &str) -> String {
        format!("secrets#{project}")
    }

    pub fn journal(commit: &str) -> String {
        format!("journal#{commit}")
    }
}

impl Key {
    pub fn new(partition: impl Into<String>, sort: impl Into<String>) -> Key {
        Key { partition: partition.into(), sort: sort.into() }
    }

    pub fn document(kind: &str, project: &str, id: &str) -> Key {
        Key::new(partition::documents(kind), format!("{project}#{id}"))
    }

    pub fn revision(kind: &str, id: &str, revision: i64) -> Key {
        Key::new(partition::revisions(kind, id), ordered(revision))
    }

    pub fn audit(project: &str, sequence: i64) -> Key {
        Key::new(partition::audit(project), ordered(sequence))
    }

    pub fn secret(project: &str, id: &str) -> Key {
        Key::new(partition::secrets(project), id)
    }

    pub fn secret_owner(id: &str) -> Key {
        Key::new(format!("secretowner#{id}"), "secretowner")
    }

    pub fn token(hash: &str) -> Key {
        Key::new(format!("token#{hash}"), "token")
    }

    pub fn lease(name: &str) -> Key {
        Key::new(format!("lease#{name}"), "lease")
    }

    pub fn journal(commit: &str, part: usize) -> Key {
        Key::new(partition::journal(commit), ordered(part as i64))
    }

    pub fn fence() -> Key {
        Key::new("fence", "fence")
    }

    /// The item that has only this key.
    pub fn item(&self) -> Item {
        Item::from([(PARTITION_KEY, text(&*self.partition)), (SORT_KEY, text(&*self.sort))])
    }

    /// Refuses a key DynamoDB refuses, before anything is written with it: a write already decided in a pending
    /// commit must be one the table accepts.
    pub fn check(&self) -> Result<()> {
        let holds = |part: &str, limit: usize| !part.is_empty() && part.len() <= limit;
        ensure(
            holds(&self.partition, MAX_PARTITION_KEY_BYTES) && holds(&self.sort, MAX_SORT_KEY_BYTES),
            Code::InvalidInput,
        )
    }
}

/// One item of the table, its keys included.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item(HashMap<String, AttributeValue>);

impl Item {
    pub fn key(&self) -> Key {
        Key::new(self.text(PARTITION_KEY), self.text(SORT_KEY))
    }

    /// The string attribute, empty when the item has none.
    pub fn text(&self, name: &str) -> &str {
        match self.0.get(name) {
            Some(AttributeValue::S(value)) => value,
            _ => "",
        }
    }

    /// The string attribute taken out of the item (see [`Item::text`]).
    pub fn take_text(&mut self, name: &str) -> String {
        match self.0.remove(name) {
            Some(AttributeValue::S(value)) => value,
            _ => String::new(),
        }
    }

    /// The integer attribute, 0 when the item has none.
    pub fn number(&self, name: &str) -> i64 {
        match self.0.get(name) {
            Some(AttributeValue::N(value)) => value.parse().unwrap_or(0),
            _ => 0,
        }
    }

    /// The item an attribute holds.
    pub fn nested(&self, name: &str) -> Option<Item> {
        match self.0.get(name) {
            Some(AttributeValue::M(attributes)) => Some(Item(attributes.clone())),
            _ => None,
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn set(&mut self, name: &str, value: AttributeValue) {
        self.0.insert(name.to_owned(), value);
    }

    /// The item with an attribute set.
    pub fn with(mut self, name: &str, value: AttributeValue) -> Item {
        self.set(name, value);
        self
    }

    /// Adds the other item's attributes to this one's.
    pub fn extend(&mut self, other: Item) {
        self.0.extend(other.0);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_attributes(self) -> HashMap<String, AttributeValue> {
        self.0
    }

    /// Estimates the bytes DynamoDB counts for the item: its attribute names and values.
    pub fn size(&self) -> usize {
        size(&self.0)
    }
}

fn size(attributes: &HashMap<String, AttributeValue>) -> usize {
    let value = |value: &AttributeValue| match value {
        AttributeValue::S(text) => text.len(),
        AttributeValue::N(number) => number.len() + 1,
        AttributeValue::M(nested) => size(nested) + 3 + nested.len(),
        _ => 1,
    };
    attributes.iter().map(|(name, attribute)| name.len() + value(attribute)).sum()
}

impl From<HashMap<String, AttributeValue>> for Item {
    fn from(attributes: HashMap<String, AttributeValue>) -> Item {
        Item(attributes)
    }
}

impl<const N: usize> From<[(&str, AttributeValue); N]> for Item {
    fn from(attributes: [(&str, AttributeValue); N]) -> Item {
        Item(attributes.into_iter().map(|(name, value)| (name.to_owned(), value)).collect())
    }
}

/// The id of a document listed by project: its sort key after its project.
pub fn document_id(document: &Item) -> &str {
    let sort = document.text(SORT_KEY);
    sort.strip_prefix(document.text(PROJECT)).and_then(|rest| rest.strip_prefix('#')).unwrap_or(sort)
}

/// A number as a sort key: zero-padded to the digits of the largest one.
pub fn ordered(number: i64) -> String {
    format!("{number:019}")
}

pub fn text(value: impl Into<String>) -> AttributeValue {
    AttributeValue::S(value.into())
}

pub fn number(value: i64) -> AttributeValue {
    AttributeValue::N(value.to_string())
}

/// The value of an attribute that only marks its item.
pub fn flag() -> AttributeValue {
    AttributeValue::Bool(true)
}
