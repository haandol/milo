//! Connecting a project and changing what belongs to it.

use base::Result;
use cstore::ProjectStatus;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::{Object, Raw, Value, obj};
use records::object;
use routes::{Api, id, project_id};

use crate::input::{MemberChange, reviewer_input};

/// The projects the actor is a member of, each with the actor's role.
pub(crate) async fn list(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let mut projects = Vec::new();
    for project in api.services.projects.list(ctx, &actor.id).await? {
        let project = object(&project)?;
        let role = api.context().role(ctx, &actor.id, &project.text("id")).await?;
        projects.push(project.with("role", role.as_str()));
    }
    Ok(obj! { "projects" => projects })
}

pub(crate) async fn create(api: &Api, ctx: &Ctx, request: &Request, response: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let project = api.services.projects.create(ctx, &actor.id, &request.json_body()?).await?;
    response.set_status(201);
    Ok(project.raw().clone())
}

/// Changes a project's status or settings. The work of a project that is no longer active stops, and so do the merges it
/// queued.
pub(crate) async fn change(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let services = &api.services;
    let project = services.projects.change(ctx, &actor.id, project_id(request), &request.json_body()?).await?;
    if project.value.status != ProjectStatus::Active {
        services.runs.interrupt_project(ctx, &project.value.id).await?;
        services.automation.stop_queued(ctx, &actor, &project.value.id, None).await?;
    }
    Ok(project.raw().clone())
}

pub(crate) async fn reconnect(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let projects = &api.services.projects;
    let project = projects.reconnect(ctx, &actor.id, project_id(request), &request.json_body()?).await?;
    api.services.runs.interrupt_project(ctx, &project.value.id).await?;
    Ok(project.raw().clone())
}

pub(crate) async fn factory_draft(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let actor = api.actor(ctx, request).await?;
    let draft = api.services.factory_drafts.draft(ctx, &actor.id, project_id(request)).await?;
    Ok(obj! { "draft" => Value::or_null(draft.map(|draft| draft.raw().clone())) })
}

pub(crate) async fn save_factory_draft(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let drafts = &api.services.factory_drafts;
    let draft = drafts.save(ctx, &actor.id, project_id(request), &request.json_body()?).await?;
    Ok(draft.raw().clone())
}

pub(crate) async fn set_reviewer(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let input = reviewer_input(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let projects = &api.services.projects;
    let reviewer = projects.reviewer(ctx, &actor.id, project_id(request), id(request), &input).await?;
    Ok(reviewer.raw().clone())
}

pub(crate) async fn set_member(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Object> {
    let MemberChange { role, domain_expert } = MemberChange::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let projects = &api.services.projects;
    projects.member(ctx, &actor.id, project_id(request), id(request), role, domain_expert).await?;
    Ok(obj! { "ok" => true })
}
