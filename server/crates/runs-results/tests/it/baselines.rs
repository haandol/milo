//! What a project's initialization proposes.

use cruntime::RuntimeSnapshotFile;
use cstore::{Baseline, FactoryGoal};
use jsjson::{Value, obj};

use crate::recording::{RECORDING, snapshot, with_argument};
use crate::scene::Scene;

/// The pull request that commits the project's verified definition also brings the factory loop's, so that both loops have
/// a file to edit. A file the repository already has is the repository's.
#[tokio::test(flavor = "multi_thread")]
async fn an_initialization_adds_the_factory_loops_definition_only_when_it_is_missing() {
    // The import verified the project's draft and proposed a definition of its own, which it is refused for: here it
    // proposes nothing itself.
    let recorded = RECORDING.find("never takes a definition the import itself proposes", "accept", 0);
    let missing = with_argument(recorded, "candidate", |candidate| {
        candidate.set("changes", Value::Array(Vec::new()));
    });
    let present = with_argument(&missing, "candidate", |candidate| {
        let read = obj! { "path" => factory::LOOP_PATH, "status" => "analyzed", "reason" => "Read." };
        let coverage = candidate.get_mut("coverage").and_then(Value::as_array_mut).expect("the coverage");
        coverage.push(read.into());
    });
    let without = snapshot(recorded);
    let mut with = without.clone();
    with.files.push(RuntimeSnapshotFile { path: factory::LOOP_PATH.to_owned(), ..without.files[0].clone() });

    for (case, snapshot, is_added) in [(missing, without, true), (present, with, false)] {
        let Some(scene) = Scene::start(&case).await else { return };
        let (id, args) = (case.args.text("id"), &case.args);
        let (candidate, result) = (args.object("candidate").unwrap(), args.object("result").unwrap());
        scene.results.accept(&scene.world.ctx, &id, candidate, result, &snapshot, false).await.unwrap();

        let baselines: Vec<Baseline> = scene.listed().await;
        let changes: Vec<_> = baselines.iter().flat_map(|baseline| &baseline.changes).collect();
        let proposed = |path: &str| changes.iter().find(|change| change.path == path);
        assert!(proposed("MILO.md").is_some(), "the verified definition is not proposed");
        let factory_loop = proposed(factory::LOOP_PATH);
        assert_eq!(factory_loop.is_some(), is_added);
        if let Some(change) = factory_loop {
            let content = change.content.as_deref().expect("the proposed text");
            assert!(factory::parse(content, FactoryGoal::Factory, |_| None).is_ok());
        }
    }
}
