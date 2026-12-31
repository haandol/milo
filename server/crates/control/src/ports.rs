//! What the control plane asks of the store and of the features, as narrow as its tests replace it.

use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use observability::FactoryTelemetry;
use ports::{ConductorPort, StepOutcome};
use runs::{ClaimPicks, Runs};
use store::{Guard, Lease, Store};

/// The leases a pass holds, in the canonical store, and the check every guarded transaction makes; each is [`Store`]'s
/// method of the name.
#[async_trait]
pub trait LeaseStore: Send + Sync {
    async fn acquire_lease(
        &self,
        ctx: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>>;
    async fn renew_lease(&self, ctx: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>>;
    async fn release_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()>;
    async fn assert_lease(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<()>;
    fn set_lease_guard(&self, guard: Option<Guard>);
}

#[async_trait]
impl LeaseStore for Store {
    async fn acquire_lease(
        &self,
        ctx: &Ctx,
        name: &str,
        owner: &str,
        now: i64,
        duration: i64,
    ) -> Result<Option<Lease>> {
        Store::acquire_lease(self, ctx, name, owner, now, duration).await
    }

    async fn renew_lease(&self, ctx: &Ctx, lease: &Lease, now: i64, duration: i64) -> Result<Option<Lease>> {
        Store::renew_lease(self, ctx, lease, now, duration).await
    }

    async fn release_lease(&self, ctx: &Ctx, lease: &Lease) -> Result<()> {
        Store::release_lease(self, ctx, lease).await
    }

    async fn assert_lease(&self, ctx: &Ctx, lease: &Lease, now: i64) -> Result<()> {
        Store::assert_lease(self, ctx, lease, now).await
    }

    fn set_lease_guard(&self, guard: Option<Guard>) {
        Store::set_lease_guard(self, guard);
    }
}

/// The runs as a pass uses them; each is [`Runs`]' method of the name.
#[async_trait]
pub trait PassRuns: Send + Sync {
    async fn judge_stops(&self, ctx: &Ctx, conductors: &dyn ConductorPort, horizon: f64) -> Result<Option<f64>>;
    async fn dispatch(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        picks: &mut dyn ClaimPicks,
    ) -> Result<Option<f64>>;
    async fn recover_publications(&self, ctx: &Ctx, admitted_before: f64) -> Result<()>;
    async fn confirm_ends(&self, ctx: &Ctx) -> Result<()>;
}

#[async_trait]
impl PassRuns for Runs {
    async fn judge_stops(&self, ctx: &Ctx, conductors: &dyn ConductorPort, horizon: f64) -> Result<Option<f64>> {
        Runs::judge_stops(self, ctx, conductors, Some(horizon)).await
    }

    async fn dispatch(
        &self,
        ctx: &Ctx,
        conductors: &dyn ConductorPort,
        picks: &mut dyn ClaimPicks,
    ) -> Result<Option<f64>> {
        Runs::dispatch(self, ctx, conductors, Some(picks)).await
    }

    async fn recover_publications(&self, ctx: &Ctx, admitted_before: f64) -> Result<()> {
        Runs::recover_publications(self, ctx, admitted_before).await
    }

    async fn confirm_ends(&self, ctx: &Ctx) -> Result<()> {
        Runs::confirm_ends(self, ctx).await
    }
}

/// The runs as a conductor step uses them; each is [`Runs`]' method of the name.
#[async_trait]
pub trait StepRuns: Send + Sync {
    async fn advance(&self, ctx: &Ctx, run_id: &str, conductor: &str, slice_ms: i64) -> Result<StepOutcome>;
    async fn handover(
        &self,
        ctx: &Ctx,
        run_id: &str,
        conductor: &str,
        conductors: &dyn ConductorPort,
    ) -> Result<bool>;
}

#[async_trait]
impl StepRuns for Runs {
    async fn advance(&self, ctx: &Ctx, run_id: &str, conductor: &str, slice_ms: i64) -> Result<StepOutcome> {
        Runs::advance(self, ctx, run_id, conductor, slice_ms).await
    }

    async fn handover(
        &self,
        ctx: &Ctx,
        run_id: &str,
        conductor: &str,
        conductors: &dyn ConductorPort,
    ) -> Result<bool> {
        Runs::handover(self, ctx, run_id, conductor, conductors).await
    }
}

/// The factory telemetry as the control plane uses it; each is [`FactoryTelemetry`]'s method of the name.
#[async_trait]
pub trait ControlTelemetry: Send + Sync {
    async fn snapshot(&self, ctx: &Ctx) -> Result<()>;
    async fn alarm_snapshot(&self, ctx: &Ctx) -> Result<()>;
    async fn send(&self, wait: Duration);
}

#[async_trait]
impl ControlTelemetry for FactoryTelemetry {
    async fn snapshot(&self, ctx: &Ctx) -> Result<()> {
        FactoryTelemetry::snapshot(self, ctx).await
    }

    async fn alarm_snapshot(&self, ctx: &Ctx) -> Result<()> {
        FactoryTelemetry::alarm_snapshot(self, ctx).await
    }

    async fn send(&self, wait: Duration) {
        FactoryTelemetry::send(self, wait).await;
    }
}
