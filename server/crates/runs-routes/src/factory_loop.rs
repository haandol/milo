//! The factory loop: patterns and their reviews, the evolutions they lead to, and improvement batches.

use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::{Object, Raw, Value, obj};
use loop_records::FactoryLoopDefinitions;
use routes::{Api, id, input, project_id};

pub(crate) async fn patterns(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let patterns = api.services.evolutions.patterns(ctx, &actor.id, project_id(request)).await?;
    Ok(obj! { "patterns" => patterns.iter().map(|pattern| pattern.object()).collect::<Value>() })
}

pub(crate) async fn pattern_periods(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let periods = api.services.pattern_periods.list(ctx, &actor.id, project_id(request)).await?;
    Ok(obj! { "periods" => periods.iter().map(|period| period.raw()).collect::<Value>() })
}

/// An administrator's immediate review of the patterns, a period of its own that is evaluated like a scheduled one.
pub(crate) async fn start_pattern_period(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let period = api.services.pattern_periods.start(ctx, &actor.id, project_id(request), body).await?;
    Ok(period.raw().clone())
}

/// Activates the exact definition the repository's `.milo/factory/MILO.md` yielded.
pub(crate) async fn activate_definition(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let definitions = FactoryLoopDefinitions::new(api.services.context.clone());
    let project = definitions.activate(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(project.raw().clone())
}

pub(crate) async fn request_review(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let evolutions = &api.services.evolutions;
    let run = evolutions.request_review(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(run.raw().clone())
}

pub(crate) async fn generate(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let evolutions = &api.services.evolutions;
    let run = evolutions.generate(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(run.raw().clone())
}

pub(crate) async fn prepare(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let evolutions = &api.services.evolutions;
    let evolution = evolutions.prepare(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(evolution.raw().clone())
}

pub(crate) async fn confirm(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let evolutions = &api.services.evolutions;
    let evolution = evolutions.confirm(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(evolution.raw().clone())
}

pub(crate) async fn activate(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let evolutions = &api.services.evolutions;
    let evolution = evolutions.activate(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(evolution.raw().clone())
}

pub(crate) async fn reject(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let evolutions = &api.services.evolutions;
    let evolution = evolutions.reject(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(evolution.raw().clone())
}

pub(crate) async fn rework(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let evolutions = &api.services.evolutions;
    let evolution = evolutions.rework(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(evolution.raw().clone())
}

/// What a member may do with an improvement batch now, as the server would decide each request.
pub(crate) async fn improvement_actions(
    api: &Api,
    ctx: &Ctx,
    request: &Request,
    _: &mut Response,
) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let improvements = &api.services.improvements;
    let actions = improvements.actions(ctx, &actor.id, project_id(request), id(request)).await?;
    Ok(actions.object())
}

/// Compares a merged batch again, or works it again without the points left out.
pub(crate) async fn recompare_improvement(
    api: &Api,
    ctx: &Ctx,
    request: &Request,
    _: &mut Response,
) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let improvements = &api.services.improvements;
    let run = improvements.recompare(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(run.raw().clone())
}

/// Ends a batch that nothing presents or decides any more, with a reason.
pub(crate) async fn end_improvement(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let improvements = &api.services.improvements;
    let run = improvements.end(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(run.raw().clone())
}
