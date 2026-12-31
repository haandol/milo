//! Prepares a round's Git workspace from the fixed source snapshot and reads back what the round changed.
//!
//! A workspace is materialized with Git that runs no hooks, filters, inherited configuration or global ignore rules, so
//! repository content cannot run code or rewrite what is read back. Its tree is always read from the file system after
//! the round, never from candidate-reported diffs. One request's workspace is also kept in session storage as a cache
//! that the request's rounds reuse: [`open_round`], [`close_round`], [`discard_cache`].
//!
//! A refusal is a [`rt_process::RuntimeFailure`]. Any other error is storage that failed.

mod cache;
mod stamps;
mod start;
mod tree;
mod workspace;

pub use cache::{
    BeforeRemoval, Discarded, Round, RoundOptions, changes_digest, close_round, discard_cache, open_round,
};
pub use start::CHANGE_CONTENT_MAX;
pub use tree::{File, Tree, in_walk_order, read_tree, unchanged_source};
pub use workspace::{Workspace, materialize, prepare};

use base::Error;
use cruntime::RuntimeError;
use rt_process::RuntimeFailure;

fn invalid_input() -> Error {
    RuntimeFailure(RuntimeError::InvalidInput).into()
}
