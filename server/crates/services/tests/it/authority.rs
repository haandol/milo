//! The authority of an isolated execution while its project and its user change.

use cstore::{Membership, Project, ProjectStatus, Run, User, WorkRequest};
use domain::{Code, code_of};
use jsjson::{Object, obj};
use platform::membership_id;
use ports::Scope;
use services::authorize_runtime;

use crate::recording::RECORDING;
use crate::world::World;

const STRANGER: &str = "stranger";

/// The scope of the queued run's execution, by its performer.
fn execution() -> Scope {
    let [project_id, actor_id, run_id] = ["project", "actor", "queued"].map(|name| RECORDING.id(name).to_owned());
    Scope { project_id, actor_id, run_id: Some(run_id) }
}

/// The same project and user without a run.
fn assessment() -> Scope {
    Scope { run_id: None, ..execution() }
}

impl World {
    /// Why the scope is refused; None when it is allowed.
    async fn refusal(&self, scope: &Scope) -> Option<Code> {
        let authorized = authorize_runtime(&self.recorded.ctx, &self.services.context, scope).await;
        authorized.err().map(|error| code_of(&error))
    }

    async fn set_status(&self, status: ProjectStatus) {
        let Scope { project_id, actor_id, .. } = execution();
        let revision = self.stored::<Project>(&project_id).await.value.revision;
        let input = obj! { "revision" => revision, "status" => status.as_str() }.into();
        let changed = self.services.projects.change(&self.recorded.ctx, &actor_id, &project_id, &input).await;
        changed.expect("the changed project");
    }
}

/// Read-only assessment stays available while the project is paused and the execution of a run does not. A disconnected
/// project allows neither, and a disabled user nothing.
#[tokio::test]
async fn the_authority_of_an_execution_follows_the_project_and_the_user() {
    let Some(world) = World::start("cancel").await else { return };
    assert_eq!((world.refusal(&assessment()).await, world.refusal(&execution()).await), (None, None));
    world.set_status(ProjectStatus::Paused).await;
    let refused = Some(Code::NotReady);
    assert_eq!((world.refusal(&assessment()).await, world.refusal(&execution()).await), (None, refused));
    world.set_status(ProjectStatus::Disconnected).await;
    assert_eq!(world.refusal(&assessment()).await, Some(Code::NotReady));
    world.edit::<User>(&execution().actor_id, |user| user.with("enabled", false)).await;
    assert_eq!(world.refusal(&assessment()).await, Some(Code::Unauthenticated));
}

/// Someone outside the project may do nothing in it and a viewer not even assess it. Nobody executes another's run or names a
/// project that is not the run's.
#[tokio::test]
async fn only_the_performer_may_execute_a_run() {
    let Some(world) = World::start("cancel").await else { return };
    let user = world.stored::<User>(&execution().actor_id).await.object().clone();
    world.put::<User>(user.with("id", STRANGER).with("operator", false), 0.0).await;
    let by_stranger = |scope: Scope| Scope { actor_id: STRANGER.to_owned(), ..scope };
    assert_eq!(world.refusal(&by_stranger(assessment())).await, Some(Code::Forbidden));
    assert_eq!(world.refusal(&by_stranger(execution())).await, Some(Code::Forbidden));

    let id = membership_id(&execution().project_id, STRANGER);
    let performers = world.all::<Membership>().await.pop().expect("the performer's membership");
    let viewer = performers.object().clone().with("id", &*id).with("userId", STRANGER).with("role", "viewer");
    world.put::<Membership>(viewer, 0.0).await;
    assert_eq!(world.refusal(&by_stranger(assessment())).await, Some(Code::Forbidden));
    world.edit::<Membership>(&id, |member| member.with("role", "admin")).await;
    assert_eq!(world.refusal(&by_stranger(assessment())).await, None);
    assert_eq!(world.refusal(&by_stranger(execution())).await, Some(Code::Forbidden));

    let project = world.stored::<Project>(&execution().project_id).await.object().clone();
    let other = project.with("id", "other");
    let id = membership_id("other", &execution().actor_id);
    world.put::<Project>(other, 0.0).await;
    let member = performers.object().clone().with("id", &*id).with("projectId", "other");
    world.put::<Membership>(member, 0.0).await;
    let elsewhere = Scope { project_id: "other".to_owned(), ..execution() };
    assert_eq!(world.refusal(&elsewhere).await, Some(Code::Forbidden));
}

/// A run that was asked to stop, or whose request was cancelled, may not go on.
#[tokio::test]
async fn cancelled_work_may_not_be_executed() {
    let Some(world) = World::start("cancel").await else { return };
    let run_id = RECORDING.id("queued");
    let cancel = |record: Object, is_cancelled: bool| record.with("cancelRequested", is_cancelled);
    world.edit::<Run>(run_id, |run| cancel(run, true)).await;
    assert_eq!(world.refusal(&execution()).await, Some(Code::Cancelled));
    let run: Run = world.edit(run_id, |run| cancel(run, false)).await;
    assert_eq!(world.refusal(&execution()).await, None);
    let request_id = run.request_id.expect("the run's request");
    world.edit::<WorkRequest>(&request_id, |request| request.with("state", "cancelled")).await;
    assert_eq!(world.refusal(&execution()).await, Some(Code::Cancelled));
}
