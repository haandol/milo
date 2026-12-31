//! What every API feature works through: the [`Context`] with the canonical store, the source, tracker and runner ports,
//! the clock, telemetry and the operational log; the authority checks; and the helpers all features share.
//!
//! The authority checks read the caller's current state at each admission, so a frozen job never carries authority. The
//! context wraps the ports it is given: a dispatcher tick lists the work once ([`Context::reading`]), the write that
//! ends a run freezes its cost estimate ([`RunEndObserver`]), a provider's answers are checked against the project's
//! credentials, and a runner is sent only what the runtime contract defines.

mod authority;
mod basis;
mod context;
mod contract_runner;
mod current_source;
mod hash;
mod operations_log;
mod person_text;
mod random;
mod run_ends;
mod settings;
mod source;
mod state_store;
mod texts;
mod tick_snapshot;

pub use authority::{ACTIVE_SOURCE_PROVIDERS, ensure_active, membership_id};
pub use basis::Model;
pub use context::{Clock, Context, DecisionBasis, Dependencies, Entity, OperationsLog};
pub use current_source::{capabilities_object, source_credential};
pub use hash::{hash, hash_text};
pub use operations_log::{CostLog, LogKeys, OperationsLogEntry, Panicked};
pub use person_text::{ensure_no_project_secret, redact_prose};
pub use random::random_uuid;
pub use run_ends::RunEndObserver;
pub use settings::{
    DAILY_TOKEN_WINDOW_MS, DEFAULT_CONCURRENCY, DEFAULT_DAILY_TOKEN_LIMIT, DEFAULT_NAMESPACE, InvalidConcurrency,
    InvalidDailyTokenLimit, MAX_CONCURRENCY, MAX_DAILY_TOKEN_LIMIT, concurrency_setting, daily_token_limit_setting,
};
pub use source::EXCLUDED_CONTENT_REASON;
pub use state_store::StateStore;
pub use tick_snapshot::is_work_list_kind;
