//! Tasks of Milo's pull requests: what delivery and review ask the runs feature to admit ([`PullTaskQueue`]), what the
//! runs feature asks them to run ([`PullTaskExecutor`]), and what a round keeps of the workspace hooks it reported
//! ([`StoredHook`]).

mod hooks;
mod tasks;

pub use hooks::{HOOK_OUTPUT_MAX, MAX_REPORTED_HOOKS, StoredHook, hook_records, round_hooks};
pub use tasks::{PullTask, PullTaskExecutor, PullTaskOutcome, PullTaskQueue};
