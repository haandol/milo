//! The records of a store, compared by kind and id.

use std::collections::BTreeMap;

use jsjson::Object;
use store::Kind;

use crate::RenamedIds;

/// Records by kind and id, each as its JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Records(BTreeMap<Kind, BTreeMap<String, String>>);

impl Records {
    pub fn insert(&mut self, kind: Kind, id: String, json: String) {
        self.0.entry(kind).or_default().insert(id, json);
    }

    pub fn json(&self, kind: Kind, id: &str) -> Option<&str> {
        self.0.get(&kind)?.get(id).map(String::as_str)
    }

    /// The kinds with a record.
    pub fn kinds(&self) -> impl Iterator<Item = Kind> {
        self.0.keys().copied()
    }

    /// The records of the kind with their ids, in the order of the ids.
    pub fn of(&self, kind: Kind) -> impl Iterator<Item = (&str, &str)> {
        self.0.get(&kind).into_iter().flatten().map(|(id, json)| (&**id, &**json))
    }

    /// The record, which must be there.
    pub fn object(&self, kind: Kind, id: &str) -> Object {
        object(self.json(kind, id).unwrap_or_else(|| panic!("no {kind} {id}")))
    }

    pub fn objects(&self, kind: Kind) -> Vec<Object> {
        self.of(kind).map(|(_, json)| object(json)).collect()
    }

    /// Every record with its kind.
    pub fn all(&self) -> impl Iterator<Item = (Kind, Object)> {
        self.0.iter().flat_map(|(kind, records)| records.values().map(|json| (*kind, object(json))))
    }

    /// The records with `change` made to the JSON of each.
    pub fn map(self, change: impl Fn(Kind, &str) -> String) -> Records {
        let changed = self.0.into_iter().map(|(kind, records)| {
            (kind, records.into_iter().map(|(id, json)| (id, change(kind, &json))).collect())
        });
        Records(changed.collect())
    }

    /// The records with these ids in their place, in the records themselves and wherever one names another.
    pub fn renamed(&self, ids: &RenamedIds) -> Records {
        let mut renamed = Records::default();
        for (kind, records) in &self.0 {
            for (id, json) in records {
                renamed.insert(*kind, ids.applied(id), ids.applied(json));
            }
        }
        renamed
    }

    /// How these records, once renamed, differ from the recorded ones in the kinds: one text for each record.
    pub fn differences(&self, recorded: &Records, kinds: &[Kind]) -> Vec<String> {
        let mut differences = Vec::new();
        for &kind in kinds {
            for (id, json) in self.of(kind) {
                match recorded.json(kind, id) {
                    None => {
                        differences.push(format!("{kind} {id} was written, which no recorded call did: {json}"))
                    }
                    Some(wanted) if wanted != json => {
                        differences.push(format!("{kind} {id}:\n got {json}\nwant {wanted}"));
                    }
                    Some(_) => {}
                }
            }
            let missing = recorded.of(kind).filter(|(id, _)| self.json(kind, id).is_none());
            differences.extend(missing.map(|(id, json)| format!("{kind} {id} was not written: {json}")));
        }
        differences
    }
}

pub(crate) fn object(json: &str) -> Object {
    jsjson::decode(json.as_bytes()).expect("a record")
}
