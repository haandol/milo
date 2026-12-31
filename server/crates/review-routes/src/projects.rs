//! How a project reviews and what it keeps to judge reviews by.

use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::Raw;
use routes::input::Switch;
use routes::{Api, id, project_id};

use crate::input::ReviewModeChange;

pub(crate) async fn mark_example(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let example = api.services.automation.mark(ctx, &actor, project_id(request), &request.json_body()?).await?;
    Ok(example.raw().clone())
}

pub(crate) async fn archive_case(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let cases = &api.services.evaluation_cases;
    let case = cases.archive(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(case.raw().clone())
}

pub(crate) async fn set_review_mode(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let ReviewModeChange { revision, mode } = ReviewModeChange::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let automation = &api.services.automation;
    let project = automation.set_review_mode(ctx, &actor, project_id(request), mode, revision).await?;
    Ok(project.raw().clone())
}

/// Turns solo operation on or off, which a project is without until an administrator turns it on.
pub(crate) async fn set_solo_operation(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let Switch { is_enabled, revision } = Switch::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let automation = &api.services.automation;
    let project = automation.set_solo_operation(ctx, &actor, project_id(request), is_enabled, revision).await?;
    Ok(project.raw().clone())
}
