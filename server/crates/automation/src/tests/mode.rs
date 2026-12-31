//! An administrator's choices of a project.

use domain::Code;
use jsjson::obj;
use replaytest::ports::World;
use store::Kind;

use super::support::{FIXTURE, Services, Shared, after, find};
use crate::automation::code_of;

/// The choice names who made it. One about an earlier revision of the project, or by a contributor, changes nothing.
#[tokio::test]
async fn solo_operation_is_an_administrators_choice_at_the_reviewed_revision() {
    let case = find("", "setReviewMode", |case| case.failure.is_none());
    let Some(world) = World::start(&FIXTURE, &after(case)).await else { return };
    let services = Services::of(&world, case);
    let shared = Shared::of(&world);
    let project_id = &case.args.text("projectId");
    let choose = async |name: &str, is_enabled, revision| {
        let actor = world.user(name).await;
        services.automation.set_solo_operation(&world.ctx, &actor, project_id, is_enabled, revision).await
    };
    let admin = &case.args.text("actor");
    let revision = shared.object(Kind::Projects, project_id).await.number("revision").expect("the revision");

    choose(admin, true, revision).await.unwrap();
    let chosen = shared.object(Kind::Projects, project_id).await;
    let choice = obj! { "enabled" => true, "changedBy" => admin, "changedAt" => shared.now() };
    assert_eq!(chosen.object("soloOperation").map(|solo| solo.to_json()), Some(choice.to_json()));

    assert_eq!(choose(admin, false, revision).await.err().as_ref().and_then(code_of), Some(Code::Conflict));
    shared.add_contributor(project_id, "contributor").await;
    let refused = choose("contributor", false, revision + 1.0).await;
    assert_eq!(refused.err().as_ref().and_then(code_of), Some(Code::Forbidden));
    assert_eq!(shared.object(Kind::Projects, project_id).await.to_json(), chosen.to_json());
}
