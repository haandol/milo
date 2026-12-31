use base::Result;
use cstore::{ControlAction, ControlJob, ControlJobState, EventProvider, Role, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value};
use platform::Context;
use records::{Entry, listed, object, put, required};
use store::Kind;
use work_domain::tickets::polled_tracker;

/// The largest integer a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Long work on a target, left to a control job.
#[derive(Clone, Debug)]
pub struct Deferral<'a> {
    pub action: ControlAction,
    pub target_id: &'a str,
    /// The revision of the target the actor reviewed.
    pub revision: Option<f64>,
    /// The examples a rubric is validated with.
    pub example_ids: Vec<String>,
}

impl<'a> Deferral<'a> {
    /// The work without a revision or examples.
    pub fn new(action: ControlAction, target_id: &'a str) -> Deferral<'a> {
        Deferral { action, target_id, revision: None, example_ids: Vec::new() }
    }
}

/// The minimum standing deferred work needs, checked before its intent is recorded and by the worker again before it
/// runs.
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

/// Whether the project is active or a connection usable is left to the service that does the work: a rubric may be
/// validated and a tracker reconciled while the project is paused.
async fn authorize(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project_id: &str,
    work: &Deferral<'_>,
) -> Result<()> {
    let Standing { target, authority, needs_revision } = standing(work.action);
    let is_revision = |revision: f64| revision.fract() == 0.0 && (1.0..=MAX_SAFE_INTEGER).contains(&revision);
    ensure(work.revision.map_or(!needs_revision, is_revision), Code::InvalidInput)?;
    match authority {
        Authority::Role(role) => context.project(ctx, actor_id, project_id, role).await?,
        Authority::BusinessModel => context.business_model_owner(ctx, actor_id, project_id).await?,
    };
    let target = object(&context.store.require(ctx, target, work.target_id).await?)?;
    ensure(target.text("projectId") == project_id, Code::NotFound)?;
    ensure(work.action != ControlAction::EventsPoll || is_polled(context, &target), Code::NotReady)?;
    ensure(work.revision.is_none() || target.number("revision") == work.revision, Code::Conflict)?;
    if work.action == ControlAction::RunPublish && !target.member("requestId").is_nullish() {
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

/// Records the actor's intent to run the work on a target of the project, as the actor's action `control_job.queued`, once
/// the actor has the standing it needs. While the same actor's job of the same work is queued or running, that one is
/// answered instead of a second, and no action is recorded. It only records the intent: the worker runs it.
pub async fn enqueue(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project_id: &str,
    work: &Deferral<'_>,
) -> Result<Entry<ControlJob>> {
    let queued =
        context.write_once(ctx, actor_id, project_id, "control_job.queued", work.target_id, |ctx| async move {
            let store = &*context.store;
            authorize(&ctx, context, actor_id, project_id, work).await?;
            let jobs = listed::<ControlJob>(&ctx, store, Some(project_id)).await?;
            if let Some(pending) = jobs.into_iter().find(|job| is_pending(&job.value, actor_id, work)) {
                return Ok((pending, false));
            }
            let job = context.new_entity(project_id)?.object();
            let job = job.with("action", work.action.as_str()).with("targetId", work.target_id);
            let job = job.with("expectedRevision", Value::or_null(work.revision));
            let job = job.with("exampleIds", work.example_ids.clone()).with("actorId", actor_id);
            let job = job.with("state", ControlJobState::Queued.as_str());
            let unset = ["result", "error", "startedAt", "completedAt"];
            let job = unset.into_iter().fold(job, |job, key| job.with(key, Value::Null));
            Ok((put(&ctx, store, job, 0.0).await?, true))
        });
    Ok(queued.await?.0)
}

fn is_pending(job: &ControlJob, actor_id: &str, work: &Deferral<'_>) -> bool {
    matches!(job.state, ControlJobState::Queued | ControlJobState::Running)
        && job.actor_id == actor_id
        && job.action == work.action
        && job.target_id == work.target_id
        && job.expected_revision == work.revision
        && job.example_ids == work.example_ids
}
