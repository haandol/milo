//! What the store holds after a recorded call, or while it runs, beside what it held then.

use replaytest::{Records, RenamedIds, World};
use store::Kind;

use crate::recording::RECORDING;

/// Matches the ids the call drew with the recorded ones, and answers them and how the world's records then differ from the
/// recorded state. `before` is the state the call started from.
pub async fn compare(world: &World, before: usize, recorded: usize) -> (RenamedIds, Vec<String>) {
    let fixture = &RECORDING.fixture;
    let (before, recorded) = (fixture.records(before), fixture.records(recorded));
    let after = world.records(&fixture.kinds).await;
    let mut ids = RenamedIds::between(&fixture.kinds, &before, &after, &recorded);
    match_conductors(&mut ids, &before, &after, &recorded);
    let differences = after.renamed(&ids).differences(&recorded, &fixture.kinds);
    (ids, differences)
}

/// Matches the conductors and the invocations of their steps that the call named on runs with those the recorded call named
/// on the same runs: each is a new one.
fn match_conductors(ids: &mut RenamedIds, before: &Records, after: &Records, recorded: &Records) {
    for (id, _) in after.of(Kind::Runs) {
        let theirs = ids.get(id).unwrap_or(id).to_owned();
        if recorded.json(Kind::Runs, &theirs).is_none() {
            continue;
        }
        let (ours, theirs) = (after.object(Kind::Runs, id), recorded.object(Kind::Runs, &theirs));
        let names = |run: &jsjson::Object| {
            let conductor = run.object("conductor").cloned().unwrap_or_default();
            [conductor.text("id"), conductor.text("step"), run.text("segmentSpanned")]
        };
        for (ours, theirs) in names(&ours).into_iter().zip(names(&theirs)) {
            let is_known = before.json(Kind::Runs, id).is_some_and(|before| before.contains(&ours));
            if !ours.is_empty() && !theirs.is_empty() && ours != theirs && !is_known {
                ids.insert(ours, theirs);
            }
        }
    }
}
