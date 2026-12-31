//! What is remembered of raw JSON that is written as it stands.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, PoisonError};

use sha2::{Digest, Sha256};

/// The size from which a raw JSON value's verdict is remembered: a smaller one costs less to parse and write
/// again than to digest and look up.
pub(crate) const CANONICAL_MIN: usize = 512;

/// How many verdicts are remembered at most.
const CANONICAL_LIMIT: usize = 16_384;

type Key = [u8; 32];

/// The raw JSON values, by SHA-256, that writing gives back byte for byte. Writing a value depends on nothing but
/// its bytes, so the verdict holds for the process; responses write the same stored records again and again, and
/// parsing them is what costs. A value written differently is not remembered.
///
/// It keeps two generations of at most half of the limit each: once the current one is full it becomes the
/// previous one, and a value written again from the previous one moves to the current.
static CANONICAL: LazyLock<Mutex<Generations>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Generations {
    current: HashSet<Key>,
    previous: HashSet<Key>,
}

impl Generations {
    fn keep(&mut self, key: Key) {
        if self.current.len() >= CANONICAL_LIMIT / 2 {
            self.previous = std::mem::take(&mut self.current);
        }
        self.current.insert(key);
    }
}

pub(crate) fn key(text: &[u8]) -> Key {
    Sha256::digest(text).into()
}

pub(crate) fn has(key: &Key) -> bool {
    let mut known = CANONICAL.lock().unwrap_or_else(PoisonError::into_inner);
    if known.current.contains(key) {
        return true;
    }
    if known.previous.contains(key) {
        known.keep(*key);
        return true;
    }
    false
}

pub(crate) fn add(key: Key) {
    CANONICAL.lock().unwrap_or_else(PoisonError::into_inner).keep(key);
}

#[cfg(test)]
#[path = "canonical_tests.rs"]
mod tests;
