use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::Raw;
use routes::{Api, id, input, project_id};

use crate::input::ProfileRevision;

pub(crate) async fn revise(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let ProfileRevision { revision, profile } = ProfileRevision::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let projects = &api.services.projects;
    let profile = projects.revise(ctx, &actor.id, project_id(request), &profile, revision).await?;
    Ok(profile.raw().clone())
}

pub(crate) async fn activate(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let projects = &api.services.projects;
    let project = projects.activate_profile(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(project.raw().clone())
}
