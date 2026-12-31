use base::Error;
use cstore::Pull;
use domain::{Code, Failure};
use jsjson::{Object, obj};
use loop_records::{owned, pull_standings};
use records::listed;
use store::Kind;

use crate::support::{CALLS, World, records_before};

fn code(error: &Error) -> Option<Code> {
    error.find::<Failure>().map(|failure| failure.code)
}

#[tokio::test]
async fn a_record_is_read_for_its_own_project_only_and_is_otherwise_not_found_whatever_it_holds() {
    let Some(world) = World::start().await else { return };
    let mut pulls = records_before(CALLS.find("", "observe", 0));
    pulls.retain(|(kind, _)| *kind == Kind::Pulls);
    let ids: Vec<String> = pulls.iter().map(|(_, pull)| pull.text("id")).collect();
    let project_id = &pulls[0].1.text("projectId");
    pulls[0].1.delete("mergeReasons");
    world.hold(pulls).await;
    let (ctx, store) = (&world.ctx, &*world.store);

    let pull = owned::<Pull>(ctx, store, project_id, &ids[1]).await.unwrap();
    assert_eq!(pull.value.id, ids[1]);
    for (project_id, id) in [("another", &ids[1]), ("another", &ids[0]), (project_id, &"missing".to_owned())] {
        let error = owned::<Pull>(ctx, store, project_id, id).await.unwrap_err();
        assert_eq!(code(&error), Some(Code::NotFound), "{project_id} {id}");
    }
    let broken = owned::<Pull>(ctx, store, project_id, &ids[0]).await.unwrap_err();
    assert_eq!(code(&broken), None);
}

#[tokio::test]
async fn a_pull_request_that_breaks_its_contract_elsewhere_is_still_asked_where_it_stands() {
    let Some(world) = World::start().await else { return };
    let mut pulls = records_before(CALLS.find("", "observe", 0));
    pulls.retain(|(kind, _)| *kind == Kind::Pulls);
    let project_id = &pulls[0].1.text("projectId");
    pulls[0].1.delete("mergeReasons");
    pulls[1].1.delete("mergeState");
    pulls[1].1.set("tierJudgment", obj! { "tier" => 1 });
    let standing = |pull: &Object| {
        let remote = pull.object("remote").expect("a remote");
        [pull.text("id"), pull.text("runId"), remote.text("state"), remote.text("headSha")]
    };
    let expected: Vec<_> = pulls.iter().map(|(_, pull)| standing(pull)).collect();
    world.hold(pulls).await;

    let (ctx, store) = (&world.ctx, &*world.store);
    assert!(listed::<Pull>(ctx, store, Some(project_id)).await.is_err());
    let read = pull_standings(ctx, store, project_id).await.unwrap().into_iter();
    let read = read.map(|pull| [pull.id, pull.run_id, pull.remote.state.to_string(), pull.remote.head_sha]);
    assert_eq!(read.collect::<Vec<_>>(), expected);
    assert!(pull_standings(ctx, store, "another").await.unwrap().is_empty());
}
