use std::fmt;
use std::ops::{Deref, DerefMut};

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A contract object whose keys are data, such as language tools by name, kept in the order its JSON states them, as
/// a JavaScript object keeps them: the order can carry meaning. Setting a key it has keeps the key's place.
#[derive(Clone)]
pub struct Record<V>(IndexMap<String, V>);

impl<V> Record<V> {
    pub fn new() -> Record<V> {
        Record(IndexMap::new())
    }

    /// Gives the key its value: in its place when the record has it, otherwise as the last.
    pub fn set(&mut self, key: impl Into<String>, value: V) {
        self.0.insert(key.into(), value);
    }

    /// Removes the key, keeping the others' order.
    pub fn delete(&mut self, key: &str) -> Option<V> {
        self.0.shift_remove(key)
    }
}

impl<V> Default for Record<V> {
    fn default() -> Record<V> {
        Record::new()
    }
}

impl<V> Deref for Record<V> {
    type Target = IndexMap<String, V>;
    fn deref(&self) -> &IndexMap<String, V> {
        &self.0
    }
}

impl<V> DerefMut for Record<V> {
    fn deref_mut(&mut self) -> &mut IndexMap<String, V> {
        &mut self.0
    }
}

impl<V: PartialEq> PartialEq for Record<V> {
    /// Equal entries in the same order.
    fn eq(&self, other: &Record<V>) -> bool {
        self.0.len() == other.0.len() && self.0.iter().eq(other.0.iter())
    }
}

impl<V: fmt::Debug> fmt::Debug for Record<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl<K: Into<String>, V> FromIterator<(K, V)> for Record<V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Record<V> {
        Record(entries.into_iter().map(|(key, value)| (key.into(), value)).collect())
    }
}

impl<K: Into<String>, V, const N: usize> From<[(K, V); N]> for Record<V> {
    fn from(entries: [(K, V); N]) -> Record<V> {
        entries.into_iter().collect()
    }
}

impl<V> IntoIterator for Record<V> {
    type Item = (String, V);
    type IntoIter = indexmap::map::IntoIter<String, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a Record<V> {
    type Item = (&'a String, &'a V);
    type IntoIter = indexmap::map::Iter<'a, String, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<V: Serialize> Serialize for Record<V> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(&self.0)
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Record<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Record<V>, D::Error> {
        struct Entries<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> serde::de::Visitor<'de> for Entries<V> {
            type Value = Record<V>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Record<V>, A::Error> {
                let mut record = Record::new();
                while let Some((key, value)) = map.next_entry::<String, V>()? {
                    record.set(key, value);
                }
                Ok(record)
            }
        }
        deserializer.deserialize_map(Entries(std::marker::PhantomData))
    }
}
