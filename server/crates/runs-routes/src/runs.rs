use base::Result;
use ctx::Ctx;
use delivery::SettleWriteInput;
use httpapp::{Request, Response};
use jsjson::Raw;
use routes::{Api, id, input, project_id};
use work_domain::runs::ReviewWork;

use crate::input::{NewRun, WriteSettlement, settlement};

pub(crate) async fn start(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let NewRun { kind, request_id } = NewRun::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let (runs, review) = (&api.services.runs, ReviewWork::default());
    let run = runs.enqueue(ctx, &actor.id, project_id(request), kind, request_id.as_deref(), review).await?;
    Ok(run.raw().clone())
}

pub(crate) async fn cancel(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let run = api.services.runs.cancel(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(run.raw().clone())
}

pub(crate) async fn resume(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let run = api.services.runs.resume(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(run.raw().clone())
}

/// An administrator's settlement of a run whose end no read could establish, after they looked at the provider. Milo reads
/// once more first.
pub(crate) async fn settle(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let settlement = &settlement(&request.json_body()?)?;
    let runs = &api.services.runs;
    let run = runs.settle_end(ctx, &actor.id, project_id(request), id(request), settlement).await?;
    Ok(run.raw().clone())
}

/// An administrator's settlement of a write whose outcome no read could establish: as not applied, as applied with no
/// commit of its own identified or, for a publication a person rewrote, as rewritten. Milo reads once more first.
pub(crate) async fn settle_write(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let WriteSettlement { settlement, outcome } = &WriteSettlement::read(&request.json_body()?)?;
    let input = SettleWriteInput { revision: settlement.revision, reason: &settlement.reason, outcome: *outcome };
    let delivery = &api.services.delivery;
    let operation = delivery.settle_write(ctx, &actor, project_id(request), id(request), input).await?;
    Ok(operation.raw().clone())
}
