use automation::PolicyRef;
use base::Result;
use cstore::ControlAction;
use ctx::Ctx;
use httpapp::{Reply, Request, Response};
use jsjson::Raw;
use records::stored_object;
use routes::{Api, Deferral, id, input, project_id};
use store::Kind;

use crate::input::Validation;

pub(crate) async fn draft(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let policy = api.services.automation.draft(ctx, &actor, project_id(request), &request.json_body()?).await?;
    Ok(policy.raw().clone())
}

pub(crate) async fn validate(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    let Validation { revision, example_ids } = Validation::read(&request.json_body()?)?;
    let (project_id, id) = (project_id(request), id(request));
    if api.defers_long_work {
        let work = Deferral::new(ControlAction::PolicyValidate, id);
        let work = Deferral { revision: Some(revision), example_ids, ..work };
        return Ok(api.defer(ctx, request, work).await?.into());
    }
    let actor = api.actor(ctx, request).await?;
    let policy = PolicyRef { id: id.to_owned(), project_id: project_id.to_owned(), revision };
    let policy = api.services.automation.validate(ctx, &actor, &policy, &example_ids, None).await?;
    Ok(policy.raw().clone().into())
}

pub(crate) async fn activate(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let automation = &api.services.automation;
    let policy = automation.activate(ctx, &actor, project_id(request), id(request), revision).await?;
    Ok(policy.raw().clone())
}

/// Pauses the active rubric. Without one every pull request is of the high tier, so the merges it queued stop.
pub(crate) async fn pause(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let (automation, project_id) = (&api.services.automation, project_id(request));
    let policy = automation.pause(ctx, &actor, project_id, id(request), revision).await?;
    automation.stop_queued(ctx, &actor, project_id, None).await?;
    Ok(policy.raw().clone())
}

/// Archives a rubric. The active one leaves every pull request of the high tier, as its pause does.
pub(crate) async fn archive(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let (automation, project_id, id) = (&api.services.automation, project_id(request), id(request));
    // The archive checks the revision again, so the status of that revision is the one it archives.
    let reviewed = stored_object(ctx, &*api.context().store, Kind::Policies, id).await?;
    let policy = automation.archive(ctx, &actor, project_id, id, revision).await?;
    let was_active = reviewed.is_some_and(|reviewed| {
        reviewed.number("revision") == Some(revision) && reviewed.text("status") == "active"
    });
    if was_active {
        automation.stop_queued(ctx, &actor, project_id, None).await?;
    }
    Ok(policy.raw().clone())
}
