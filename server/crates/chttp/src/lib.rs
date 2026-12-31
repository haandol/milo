//! The HTTP contract of the authentication routes: the request input each route reads and the body each answers with.
//! Its source is the hand-written documents under `contracts/http/auth`; `bun run contracts` copies them under
//! `schema/`, with the canonical-record documents they reference at their paths under `contracts/`, and generates the
//! types from them.

mod documents;
mod types;

use std::sync::LazyLock;

use schemaset::{Invalid, Set};

pub use schemaset::{Document, Nullable, Record};
pub use types::*;

static SET: LazyLock<Set> = LazyLock::new(|| Set::new(documents::DOCUMENTS.iter().copied(), &[]));

/// Where the contract's own documents are within the set.
const DIRECTORY: &str = "http/auth/";

/// Reports whether JSON text is a valid instance of the named document of the contract, such as `sessionRequest`.
pub fn validate(name: &str, raw: &[u8]) -> Result<(), Invalid> {
    SET.validate(&document(name)?, raw)
}

/// Validates JSON text against the type's document and then reads it.
pub fn decode<T: Document>(raw: &[u8]) -> Result<T, Invalid> {
    SET.decode(&document(T::NAME)?, raw)
}

fn document(name: &str) -> Result<String, Invalid> {
    if name.is_empty() || name.contains(['/', '.']) {
        return Err(Invalid::Contract(format!("{name:?} is not a document of the authentication contract")));
    }
    Ok(format!("{DIRECTORY}{name}"))
}

/// The documents of the contract.
pub fn names() -> impl Iterator<Item = &'static str> {
    SET.names().filter_map(|name| name.strip_prefix(DIRECTORY))
}
