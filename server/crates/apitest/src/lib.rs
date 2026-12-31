//! What the API's tests share: a canonical store on a table of the test's own, an identity provider that answers as told, and
//! a development installation for the programs. Only tests depend on it.

mod installation;
mod provider;
mod stores;

use std::path::PathBuf;

pub use installation::{Installation, OPERATOR_TOKEN};
pub use provider::{IdentityProvider, Keys, answer, json, segment};
pub use stores::{KEY, recorded, store};

/// The repository's root, where its contracts and documents are.
pub fn repository() -> PathBuf {
    concat!(env!("CARGO_MANIFEST_DIR"), "/../../..").into()
}
