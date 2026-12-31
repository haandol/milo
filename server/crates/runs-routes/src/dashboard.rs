//! What a screen shows of the work under way: the canvas is read from the project's records, the metrics from the operator's
//! telemetry.

use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::Object;
use routes::{Api, project_id};

pub(crate) async fn view(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    api.services.dashboard.view(ctx, &actor.id, project_id(request)).await
}

/// The execution alone: running and retrying work, holds, tokens, run time and rate limits.
pub(crate) async fn state(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    api.services.dashboard.state(ctx, &actor.id, project_id(request)).await
}

pub(crate) async fn metrics(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    api.services.dashboard.metrics(ctx, &actor.id, project_id(request)).await
}
