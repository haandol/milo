//! The write-back of every project's tickets within a pass's bound.

use cstore::{Project, ProjectStatus};
use store::Kind;
use tickets::TicketWriteBack;

use crate::recording::{Case, SERVICES, World};

/// A recorded write-back of the only project of its store, an active one, that asked its tracker more than once.
fn recorded_write_back() -> &'static Case {
    SERVICES.find(|case| {
        let is_candidate = case.call == "reconcile" && case.failure.is_none() && case.tracker.len() > 1;
        is_candidate && {
            let projects = SERVICES.listed(case.before, Kind::Projects);
            let status = |project: &jsjson::Object| {
                cstore::decode::<Project>(project.to_json().as_bytes()).expect("a project").status
            };
            matches!(&*projects, [project] if status(project) == ProjectStatus::Active)
        }
    })
}

/// Writing back every project's tickets writes what writing back the project's does, and starts no ticket's write at its
/// bound or after.
#[tokio::test]
async fn writes_every_active_projects_tickets_within_the_bound() {
    let case = recorded_write_back();
    let Some(world) = World::start(&SERVICES, case, |all| all).await else { return };
    let write_back = TicketWriteBack::new(world.context.clone());
    write_back.reconcile_all(&world.ctx, Some(case.now)).await.unwrap();
    assert_eq!(world.tracker.asked(), 0, "a tracker was asked at the bound");
    world.expect_state(case.before).await;

    write_back.reconcile_all(&world.ctx, None).await.unwrap();
    assert!(world.tracker.differences().is_empty(), "{:?}", world.tracker.differences());
    world.expect_state(case.after).await;
}
