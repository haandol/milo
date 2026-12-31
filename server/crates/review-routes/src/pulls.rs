use base::Result;
use cstore::{ControlAction, Role};
use ctx::Ctx;
use httpapp::{Reply, Request, Response};
use jsjson::Raw;
use routes::{Api, Deferral, id, project_id};

pub(crate) async fn refresh(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let pull = api.services.delivery.refresh(ctx, &actor, project_id(request), id(request)).await?;
    Ok(pull.raw().clone())
}

pub(crate) async fn classify(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    let actor = api.actor(ctx, request).await?;
    let (project_id, id) = (project_id(request), id(request));
    api.context().project(ctx, &actor.id, project_id, Role::Contributor).await?;
    if api.defers_long_work {
        let work = Deferral::new(ControlAction::PullClassify, id);
        return Ok(api.defer(ctx, request, work).await?.into());
    }
    let pull = api.services.automation.classify(ctx, &actor, project_id, id).await?;
    Ok(pull.raw().clone().into())
}

pub(crate) async fn merge(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    if api.defers_long_work {
        let work = Deferral::new(ControlAction::PullMerge, id(request));
        return Ok(api.defer(ctx, request, work).await?.into());
    }
    let actor = api.actor(ctx, request).await?;
    let pull = api.services.automation.merge(ctx, &actor, project_id(request), id(request)).await?;
    Ok(pull.raw().clone().into())
}

pub(crate) async fn counterexample(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let automation = &api.services.automation;
    let example = automation.counterexample(ctx, &actor, project_id(request), id(request), body).await?;
    Ok(example.raw().clone())
}

pub(crate) async fn raise_tier_floor(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let pull = api.services.automation.raise(ctx, &actor, project_id(request), id(request), body).await?;
    Ok(pull.raw().clone())
}

pub(crate) async fn withdraw_tier_floor(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let pull = api.services.automation.withdraw(ctx, &actor, project_id(request), id(request)).await?;
    Ok(pull.raw().clone())
}
