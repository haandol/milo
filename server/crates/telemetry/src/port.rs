//! The port the server's code holds.

use async_trait::async_trait;
use ctx::Ctx;

use crate::types::{Batch, Value};

/// Where an installation's telemetry goes. Export never fails work or makes it wait.
#[async_trait]
pub trait Port: Send + Sync {
    /// Whether data is exported at all; a disabled installation sends and asks nothing.
    fn enabled(&self) -> bool;

    /// The AWS Region data goes to; None when nothing is exported.
    fn region(&self) -> Option<&str>;

    /// The installation namespace its metrics carry as `service.namespace`; None when it does not say.
    fn namespace(&self) -> Option<&str> {
        None
    }

    /// Queues data for export; it never fails and never waits for the provider.
    fn emit(&self, batch: Batch);

    /// Sends what is queued. What cannot be sent is dropped after finite attempts, and no work hears of it. A caller that
    /// waits only so long runs it as a task of its own: dropped, it loses the requests under way.
    async fn flush(&self);

    /// Runs one instant PromQL query that answers a single number.
    async fn query(&self, ctx: &Ctx, promql: &str) -> Value;
}

/// Why every value of an installation that exports nothing is unknown.
pub const DISABLED_REASON: &str = "CloudWatch 원격 측정이 구성되지 않았습니다.";

/// An installation that exports nothing: every value is unknown.
#[derive(Clone, Copy, Debug, Default)]
pub struct Disabled;

#[async_trait]
impl Port for Disabled {
    fn enabled(&self) -> bool {
        false
    }

    fn region(&self) -> Option<&str> {
        None
    }

    fn emit(&self, _: Batch) {}

    async fn flush(&self) {}

    async fn query(&self, _: &Ctx, _: &str) -> Value {
        Value::Unknown(DISABLED_REASON.to_owned())
    }
}
