//! The authority an isolated execution needs while it runs.

use base::Result;
use cstore::{Project, ProjectStatus, Role, Run, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{Code, ensure};
use platform::{Context, ensure_active};
use ports::Scope;
use records::required;

/// Checks that an execution's scope still allows its work.
///
/// Read-only assessment, a scope without a run, remains available to a contributor while the project is paused. A run's
/// execution requires an active project (`not_ready`), the run's own performer (`forbidden`), a run not asked to stop
/// (`cancelled`) and, for a request's run, who owns the request's work and a request not cancelled (`cancelled`), or else a
/// project administrator. A disconnected project allows nothing (`not_ready`).
pub async fn authorize_runtime(ctx: &Ctx, context: &Context, scope: &Scope) -> Result<()> {
    let store = &*context.store;
    let Scope { project_id, actor_id, run_id } = scope;
    let actor_id = &context.user(ctx, actor_id).await?.id;
    let minimum = if run_id.is_some() { Role::Viewer } else { Role::Contributor };
    let project: Project = context.project(ctx, actor_id, project_id, minimum).await?;
    ensure(project.status != ProjectStatus::Disconnected, Code::NotReady)?;
    let Some(run_id) = run_id else { return Ok(()) };
    ensure_active(&project)?;
    let run = required::<Run>(ctx, store, run_id).await?.value;
    ensure(run.project_id == project.id && run.actor_id == *actor_id, Code::Forbidden)?;
    ensure(!run.cancel_requested, Code::Cancelled)?;
    let Some(request_id) = &run.request_id else {
        return context.project(ctx, actor_id, project_id, Role::Admin).await.map(drop);
    };
    let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
    context.own_request(ctx, actor_id, &request).await?;
    ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)
}
