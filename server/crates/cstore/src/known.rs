//! The record contract as the canonical store keeps it: a stored body is read as the contract knows it ([`known`])
//! and written only when the contract accepts it whole ([`check`]).

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

use bytes::Bytes;
use schemaset::Invalid;
use sha2::{Digest, Sha256};

use crate::{SET, is_kind};

/// A stored body of the record kind as the current contract knows it: without the members the contract does not know,
/// at any depth, and otherwise as stored. A body the contract accepts, a body that is not JSON, and a body of no
/// record kind are returned as they are; a body that breaks the contract in another way (a missing required field, a
/// wrong type) keeps that fault for the reader to refuse.
///
/// This is what lets the release before this one read what this one wrote: a field a later release added is ignored,
/// and a record rewritten from it carries only the fields of the writer's contract.
///
/// A body with nothing to prune is returned without validating it: the reader validates what it decodes, so the
/// contract is checked once on read. Only a body pruning changed is validated here, to keep one the contract already
/// accepts as stored.
///
/// Reads repeat the same bodies, since a pass lists the same records again and again, so a body returned as stored is
/// remembered by its digest and returned again without parsing it.
pub fn known(kind: &str, body: Bytes) -> Bytes {
    if !is_kind(kind) {
        return body;
    }
    let key = stored_key(kind, &body);
    if AS_STORED.has(&key) {
        return body;
    }
    let Ok(mut value) = jsjson::parse_bytes(&body) else { return body };
    if !SET.prune(kind, &mut value) || validate(kind, &body).is_ok() {
        AS_STORED.add(key);
        return body;
    }
    jsjson::stringify(&value).map_or(body, Bytes::from)
}

/// Reports whether the body is a valid body of the record kind under the current contract, unknown members included:
/// the store writes no other.
pub fn check(kind: &str, body: &[u8]) -> Result<(), Invalid> {
    crate::validate(kind, body)
}

/// The bodies the contract accepted. The store's documents name no formats or rules for code, so a verdict depends on
/// nothing but the kind and the bytes and holds for the process. A refused body is not remembered, so it is refused
/// every time.
static VALID: LazyLock<StoredBodies> = LazyLock::new(StoredBodies::default);

/// The bodies the contract knows whole as stored: [`known`] depends on nothing but the kind and the bytes too.
static AS_STORED: LazyLock<StoredBodies> = LazyLock::new(StoredBodies::default);

pub fn validate(kind: &str, raw: &[u8]) -> Result<(), Invalid> {
    let key = stored_key(kind, raw);
    if VALID.has(&key) {
        return Ok(());
    }
    SET.validate(kind, raw)?;
    VALID.add(key);
    Ok(())
}

type Key = [u8; 32];

/// Names a stored body of a record kind by the digest of both.
fn stored_key(kind: &str, body: &[u8]) -> Key {
    Sha256::new().chain_update(kind).chain_update([0]).chain_update(body).finalize().into()
}

/// How many bodies one [`StoredBodies`] remembers at most.
const LIMIT: usize = 16_384;

/// Remembers bodies in two generations of at most half of [`LIMIT`] each: once the current one is full it becomes the
/// previous one, and a body read again from the previous one moves to the current, so the bodies a process keeps
/// reading stay remembered while its memory stays bounded.
#[derive(Default)]
struct StoredBodies(Mutex<Generations>);

#[derive(Default)]
struct Generations {
    current: HashSet<Key>,
    previous: HashSet<Key>,
}

impl StoredBodies {
    fn has(&self, key: &Key) -> bool {
        let mut bodies = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if bodies.current.contains(key) {
            return true;
        }
        let found = bodies.previous.contains(key);
        if found {
            bodies.keep(*key);
        }
        found
    }

    fn add(&self, key: Key) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).keep(key);
    }
}

impl Generations {
    fn keep(&mut self, key: Key) {
        if self.current.len() >= LIMIT / 2 {
            self.previous = std::mem::take(&mut self.current);
        }
        self.current.insert(key);
    }
}

#[cfg(test)]
#[path = "known_tests.rs"]
mod tests;
