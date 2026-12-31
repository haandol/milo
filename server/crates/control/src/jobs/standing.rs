//! What a job needs before it runs.

use base::Result;
use cstore::{ControlAction, ControlJob, EventProvider, Role, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::Object;
use platform::Context;
use records::{object, required};
use store::Kind;
use work_domain::tickets::polled_tracker;

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

struct Standing {
    target: Kind,
    authority: Authority,
    needs_revision: bool,
}

enum Authority {
    Role(Role),
    /// An administrator or a designated domain expert, who own the meaning of the business model.
    BusinessModel,
}

fn standing(action: ControlAction) -> Standing {
    use Authority::{BusinessModel, Role as AtLeast};
    let (target, authority, needs_revision) = match action {
        ControlAction::BaselineAdopt => (Kind::Baselines, AtLeast(Role::Admin), true),
        ControlAction::OntologyAdopt => (Kind::Ontologies, BusinessModel, true),
        ControlAction::BaselinePublish => (Kind::Baselines, AtLeast(Role::Admin), true),
        ControlAction::PullClassify => (Kind::Pulls, AtLeast(Role::Contributor), false),
        ControlAction::PolicyValidate => (Kind::Policies, AtLeast(Role::Contributor), true),
        ControlAction::PullMerge => (Kind::Pulls, AtLeast(Role::Admin), false),
        ControlAction::RunPublish => (Kind::Runs, AtLeast(Role::Contributor), false),
        ControlAction::EventsPoll => (Kind::EventConnections, AtLeast(Role::Admin), false),
    };
    Standing { target, authority, needs_revision }
}

/// Checks that the job's actor still has the standing its action needs and that its target is still the revision the actor
/// reviewed. The API checked the same (`routes::enqueue`) before it recorded the intent; both change together.
///
/// Whether the project is active or a connection usable is left to the service that does the work: a rubric may be
/// validated and a tracker reconciled while the project is paused.
pub(super) async fn authorize(ctx: &Ctx, context: &Context, job: &ControlJob) -> Result<()> {
    let (actor_id, project_id) = (&job.actor_id, &job.project_id);
    let Standing { target, authority, needs_revision } = standing(job.action);
    let is_revision = |revision: f64| revision.fract() == 0.0 && (1.0..=MAX_SAFE_INTEGER).contains(&revision);
    ensure(job.expected_revision.map_or(!needs_revision, is_revision), Code::InvalidInput)?;
    match authority {
        Authority::Role(role) => context.project(ctx, actor_id, project_id, role).await?,
        Authority::BusinessModel => context.business_model_owner(ctx, actor_id, project_id).await?,
    };
    let target = object(&context.store.require(ctx, target, &job.target_id).await?)?;
    ensure(target.text("projectId") == *project_id, Code::NotFound)?;
    ensure(job.action != ControlAction::EventsPoll || is_polled(context, &target), Code::NotReady)?;
    let is_reviewed = job.expected_revision.is_none() || target.number("revision") == job.expected_revision;
    ensure(is_reviewed, Code::Conflict)?;
    if job.action == ControlAction::RunPublish && !target.member("requestId").is_nullish() {
        let request = required::<WorkRequest>(ctx, &*context.store, &target.text("requestId")).await?;
        context.own_request(ctx, actor_id, &request.value).await?;
    }
    Ok(())
}

fn is_polled(context: &Context, connection: &Object) -> bool {
    let provider = EventProvider::parse(&connection.text("provider"));
    let capabilities =
        context.events.as_ref().zip(provider).map(|(events, provider)| events.capabilities(provider));
    capabilities.is_some_and(polled_tracker)
}
