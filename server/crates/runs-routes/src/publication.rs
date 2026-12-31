use base::Result;
use cstore::{ControlAction, Role, WorkRequest};
use ctx::Ctx;
use httpapp::{Reply, Request, Response};
use records::required;
use routes::{Api, Deferral, id, project_id};

use crate::screens::project_run;

/// Publishes the change of a run, for whom its work belongs to: the owners of its request, or an administrator when it has
/// none.
pub(crate) async fn publish_run(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    let actor = api.actor(ctx, request).await?;
    let (context, project_id, id) = (api.context(), project_id(request), id(request));
    context.project(ctx, &actor.id, project_id, Role::Viewer).await?;
    let run = project_run(ctx, context, project_id, id).await?;
    if run.truthy("requestId") {
        let work = required::<WorkRequest>(ctx, &*context.store, &run.text("requestId")).await?;
        context.own_request(ctx, &actor.id, &work.value).await?;
    } else {
        context.project(ctx, &actor.id, project_id, Role::Admin).await?;
    }
    if api.defers_long_work {
        let work = Deferral::new(ControlAction::RunPublish, id);
        return Ok(api.defer(ctx, request, work).await?.into());
    }
    let pull = api.services.delivery.publish_run(ctx, &actor, project_id, id).await?;
    Ok(pull.raw().clone().into())
}
