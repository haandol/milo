//! The ids that a call and its recording drew differently.

use std::collections::BTreeMap;

use store::Kind;

use crate::Records;
use crate::records::object;

/// The ids that a call drew at random, each with the one its recording drew in its place. They are replaced wherever a
/// text contains them, so an id must be one that nothing else reads like, as a random one is.
#[derive(Clone, Debug, Default)]
pub struct RenamedIds(BTreeMap<String, String>);

/// The new records of one kind that are not matched yet: the ids of the call's own, and the recorded ones with what
/// they read once their ids are set aside.
struct Unmatched<'a> {
    kind: Kind,
    ours: Vec<&'a str>,
    recorded: Vec<(&'a str, String)>,
}

impl RenamedIds {
    /// Matches the records a call created with those its recording created: a new record is the recorded one that reads
    /// the same once the ids of both are set aside and the ids matched so far are replaced. This is repeated until nothing
    /// more matches; then the last new record of a kind on each side are matched, and it goes on. A recorded record is
    /// matched once. Records stay unmatched when several recorded ones read like them, or none does.
    ///
    /// The id of a credential that both calls sealed for a connection is matched too.
    pub fn between(kinds: &[Kind], before: &Records, after: &Records, recorded: &Records) -> RenamedIds {
        let mut ids = RenamedIds::resealed_credentials(kinds, before, after, recorded);
        let mut unmatched: Vec<Unmatched> =
            kinds.iter().map(|&kind| Unmatched::between(kind, before, after, recorded)).collect();
        loop {
            let mut matched = false;
            for new in &mut unmatched {
                matched |= new.match_alike(&mut ids, after, recorded);
            }
            if !matched && !unmatched.iter_mut().any(|new| new.match_last(&mut ids, after, recorded)) {
                return ids;
            }
        }
    }

    /// The credentials that both calls sealed anew for a record they both wrote.
    fn resealed_credentials(kinds: &[Kind], before: &Records, after: &Records, recorded: &Records) -> RenamedIds {
        let mut ids = RenamedIds::default();
        for &kind in kinds {
            for (id, theirs) in recorded.of(kind) {
                let Some(ours) = after.json(kind, id).filter(|ours| *ours != theirs) else { continue };
                let is_new =
                    |credential: &str| !before.json(kind, id).is_some_and(|json| json.contains(credential));
                ids.match_credentials(ours, theirs, is_new);
            }
        }
        ids
    }

    fn match_credentials(&mut self, ours: &str, recorded: &str, is_new: impl Fn(&str) -> bool) {
        let (ours, recorded) = (credential_id(ours), credential_id(recorded));
        if ours != recorded && !ours.is_empty() && !recorded.is_empty() && is_new(&ours) {
            self.insert(ours, recorded);
        }
    }

    /// Adds an id that no new record has, such as one that a record holds of something outside the store.
    pub fn insert(&mut self, ours: impl Into<String>, recorded: impl Into<String>) {
        self.0.insert(ours.into(), recorded.into());
    }

    /// The recorded id in the place of this one, if it was matched.
    pub fn get(&self, ours: &str) -> Option<&str> {
        self.0.get(ours).map(String::as_str)
    }

    /// The text with every matched id replaced by the recorded one.
    pub fn applied(&self, text: &str) -> String {
        self.0.iter().fold(text.to_owned(), |text, (ours, recorded)| text.replace(ours, recorded))
    }

    /// The other way round: for texts of the recording that are to name this call's records.
    pub fn reversed(&self) -> RenamedIds {
        RenamedIds(self.0.iter().map(|(ours, recorded)| (recorded.clone(), ours.clone())).collect())
    }
}

impl<'a> Unmatched<'a> {
    fn between(kind: Kind, before: &Records, after: &'a Records, recorded: &'a Records) -> Unmatched<'a> {
        let only_in = |records: &'a Records, others: &'a Records| {
            let known = move |id: &str| before.json(kind, id).is_some() || others.json(kind, id).is_some();
            records.of(kind).filter(move |(id, _)| !known(id))
        };
        Unmatched {
            kind,
            ours: only_in(after, recorded).map(|(id, _)| id).collect(),
            recorded: only_in(recorded, after).map(|(id, json)| (id, without_ids(json))).collect(),
        }
    }

    /// Matches each record that reads as exactly one recorded one does; answers whether any did.
    fn match_alike(&mut self, ids: &mut RenamedIds, after: &Records, recorded: &Records) -> bool {
        let unmatched = self.ours.len();
        for ours in std::mem::take(&mut self.ours) {
            let json = after.json(self.kind, ours).unwrap_or_default();
            let reads = without_ids(&ids.applied(json));
            let mut alike = self.recorded.iter().enumerate().filter(|(_, (_, theirs))| *theirs == reads);
            match (alike.next(), alike.next()) {
                (Some((at, _)), None) => self.link(ids, ours, at, after, recorded),
                _ => self.ours.push(ours),
            }
        }
        self.ours.len() < unmatched
    }

    /// Matches the last new record of the kind on each side, whatever they read; answers whether there were two.
    fn match_last(&mut self, ids: &mut RenamedIds, after: &Records, recorded: &Records) -> bool {
        let last = self.ours.len() == 1 && self.recorded.len() == 1;
        if last {
            let ours = self.ours.remove(0);
            self.link(ids, ours, 0, after, recorded);
        }
        last
    }

    fn link(&mut self, ids: &mut RenamedIds, ours: &str, at: usize, after: &Records, recorded: &Records) {
        let (theirs, _) = self.recorded.remove(at);
        ids.insert(ours, theirs);
        if let (Some(ours), Some(theirs)) = (after.json(self.kind, ours), recorded.json(self.kind, theirs)) {
            ids.match_credentials(ours, theirs, |_| true);
        }
    }
}

/// The id of the credential that the record's connection names, or the record itself when it is a connection; empty
/// without one.
fn credential_id(json: &str) -> String {
    let record = object(json);
    record.object("connection").unwrap_or(&record).text("credentialId")
}

/// The record without its own id and the id of its connection's credential, or of its own when it is a connection.
fn without_ids(json: &str) -> String {
    let mut record = object(json).with("id", "");
    if record.has("credentialId") {
        record.set("credentialId", "");
    }
    if let Some(connection) = record.object_mut("connection") {
        connection.set("credentialId", "");
    }
    record.to_json()
}
