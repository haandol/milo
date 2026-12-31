//! The small rule sets several features decide by, one module each: qualified approvals, execution budgets, failure
//! causes, pattern review schedules, how pull requests read to people, request texts with their answers, cost
//! estimates, run records, source providers, and what Milo's own telemetry is named.
//!
//! Nothing here does I/O. The values the rules read and answer are the contract types, and every time comes from the
//! caller.

pub mod approval;
pub mod budget;
pub mod cause;
pub mod improvement;
pub mod pull_display;
pub mod request_answers;
pub mod run_cost;
pub mod run_records;
pub mod source_providers;
pub mod telemetry;
