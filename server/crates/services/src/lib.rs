//! The API's feature services over one platform context, as the HTTP API and the worker share them without sharing a
//! serving process.
//!
//! Each feature names what it needs of another as a port or an observer. [`Services::new`] connects every one of them, so
//! the features stay independent of each other and the composition is written once. [`new_context`] makes the context, and
//! [`authorize_runtime`] is the check of an isolated execution's authority.
//!
//! # What each feature leaves to the composition
//!
//! | Of | What | Connected in | To |
//! | --- | --- | --- | --- |
//! | runs | `before_retry` | [`Services::new`], `followers` | ticket reconciliation's read before a start |
//! | runs | `evaluate_improvement` | [`Services::new`], `followers` | the improvements' evaluation |
//! | runs | `execution_ended` | [`Services::new`], `followers` | the factory telemetry's run stops |
//! | runs | `round_recorded` | [`Services::new`], `followers` | the factory telemetry's round traces |
//! | runs | `review_collected` | [`Services::new`], `followers` | review automation, which finds the review's validation |
//! | runs | `benchmark_ended` | [`Services::new`], `followers` | the benchmarks: its outcome, then the project's next replay |
//! | runs | `change_ended` | [`Services::new`], `followers` | the improvements for an improvement request, else delivery |
//! | runs | `pull_task_ended` | [`Services::new`], `followers` | review automation |
//! | runs | the executor of pull request tasks | [`Services::new`] | review automation's pull request tasks |
//! | delivery | `run_ended` | [`Services::new`], `followers` | the factory telemetry's run stops |
//! | delivery | `merged` | [`Services::new`], `followers` | the factory telemetry, once; review automation; the evaluation cases |
//! | delivery | `flaky_ci_added` | [`Services::new`], `followers` | the factory telemetry |
//! | delivery | `release_tier_label` | [`Services::new`], `followers` | review automation |
//! | automation | `validation_round` | [`Services::new`], `followers` | the factory telemetry's validation traces |
//! | benchmarks | `comparison_ended` | [`Services::new`] | the improvements |
//! | tickets | `removed` | [`Services::new`] | ticket reconciliation |
//! | platform | `run_ended` | [`Services::new`] | the factory telemetry's run cost |
//!
//! The features hold their observers weakly, so a composition is freed with its [`Services`].

mod authority;
mod delivery_port;
mod followers;
mod review_rules;
mod services;

pub use authority::authorize_runtime;
#[doc(hidden)]
pub use followers::Followers;
pub use services::{Services, new_context};
