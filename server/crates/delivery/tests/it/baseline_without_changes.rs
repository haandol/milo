use domain::{Code, code_of};
use replaytest::ports::{Case, World};
use store::Kind;

use crate::support::{FIXTURE, Services};

/// A complete import that proposes nothing has nothing to merge, so it is adopted as it is: publishing it opens no empty
/// initialization pull request.
#[tokio::test]
async fn a_complete_candidate_without_changes_is_not_published() {
    let is_first =
        |case: &&Case| case.call == "publishBaseline" && case.failure.is_none() && case.source.len() == 1;
    let published = FIXTURE.cases.iter().find(is_first).expect("a recorded initialization publication");
    let case = &Case { source: Vec::new(), ..published.clone() };
    let Some(world) = World::start(&FIXTURE, case).await else { return };
    world
        .edit(|kind, record| {
            if kind == Kind::Baselines && record.text("id") == case.args.text("baselineId") {
                record.set("changes", Vec::<String>::new());
            }
        })
        .await;
    let before = world.records().await;

    let refused = Services::of(&world, case).call(case).await.err().expect("a refusal");
    assert_eq!(code_of(&refused), Code::NotReady);
    assert_eq!(world.recording.unexpected(), Vec::<String>::new());
    assert_eq!(world.records().await, before);
}
