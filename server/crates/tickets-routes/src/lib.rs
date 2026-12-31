//! The routes of tracker connections: their creation, their poll and their write-back. Milo takes tickets in only by its
//! own authenticated reads; no route receives what a tracker would push.

use base::Result;
use cstore::{ControlAction, EventConnection, Role};
use ctx::Ctx;
use domain::{Code, ensure};
use httpapp::{Method, Reply, Request, Response};
use jsjson::{Raw, obj};
use records::required;
use routes::input::Switch;
use routes::{Api, Deferral, Routes, id, project_id};

pub fn register(routes: &mut Routes) {
    routes.handle(Method::POST, "/api/projects/:projectId/event-connections", connect);
    routes.handle(Method::POST, "/api/projects/:projectId/event-connections/:id/poll", poll);
    routes.handle(Method::POST, "/api/projects/:projectId/event-connections/:id/write-back", set_write_back);
}

async fn connect(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let connection = api.services.intake.create(ctx, &actor.id, project_id(request), body).await?;
    Ok(connection.raw().clone())
}

/// Reads the tracker now and answers how many of its events were taken in.
async fn poll(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    let (project_id, id) = (project_id(request), id(request));
    if api.defers_long_work {
        return Ok(api.defer(ctx, request, Deferral::new(ControlAction::EventsPoll, id)).await?.into());
    }
    let actor = api.actor(ctx, request).await?;
    let context = api.context();
    context.project(ctx, &actor.id, project_id, Role::Admin).await?;
    let connection = required::<EventConnection>(ctx, &*context.store, id).await?;
    ensure(connection.value.project_id == project_id, Code::NotFound)?;
    let count = api.services.intake.poll(ctx, &actor.id, id, None, None).await?;
    Ok(obj! { "count" => count }.into())
}

/// Turns what Milo writes back to the tickets of one connection off or on; it is on until an administrator turns it off.
async fn set_write_back(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let Switch { is_enabled, revision } = Switch::read(&request.json_body()?)?;
    let actor = api.actor(ctx, request).await?;
    let intake = &api.services.intake;
    let connection =
        intake.write_back(ctx, &actor.id, project_id(request), id(request), is_enabled, revision).await?;
    Ok(connection.raw().clone())
}
