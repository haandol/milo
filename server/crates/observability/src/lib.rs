//! What a project's people and the installation's operators see of the factory's work. All of it is read from the
//! canonical records and changes none of the work it shows.
//!
//! - [`Dashboard`]: a project's workflow canvas, its execution snapshot and its header values from CloudWatch.
//! - [`FactoryTelemetry`]: the metrics, spans, agent traces and alarm metrics of Milo's own work, and the `run.cost` line
//!   of each run that ended.
//! - [`Canary`]: the factory canary, a daily request that shows whether the factory still turns requests into checked pull
//!   requests.

mod activity;
mod canary;
mod canvas;
mod canvas_items;
mod counts;
mod dashboard;
mod execution_state;
mod factory_telemetry;
mod header_metrics;
#[cfg(test)]
mod header_metrics_tests;
mod run_cost;

pub use canary::Canary;
pub use dashboard::Dashboard;
pub use factory_telemetry::{FactoryTelemetry, RunStop, TELEMETRY_WAIT};
