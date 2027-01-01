//! What a project's initialization proposes.

use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use cstore::{Baseline, BaselineChangeArtifact, BaselineStatus, CoverageStatus, FactoryGoal};
use jsjson::{Object, Value, obj};
use replaytest::Case;
use store::Kind;

use crate::recording::{RECORDING, accepted, is_of_kind, snapshot, with_argument};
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
    let present = with_argument(&missing, "candidate", |candidate| analyze(candidate, factory::LOOP_PATH));
    let without = snapshot(recorded);
    let mut with = without.clone();
    with.files.push(RuntimeSnapshotFile { path: factory::LOOP_PATH.to_owned(), ..without.files[0].clone() });

    for (case, snapshot, is_added) in [(missing, without, true), (present, with, false)] {
        let Some(scene) = Scene::start(&case).await else { return };
        let baseline = accepted_baseline(&scene, &case, &snapshot).await;
        let proposed = |path: &str| baseline.changes.iter().find(|change| change.path == path);
        assert!(proposed("MILO.md").is_some(), "the verified definition is not proposed");
        let factory_loop = proposed(factory::LOOP_PATH);
        assert_eq!(factory_loop.is_some(), is_added);
        if let Some(change) = factory_loop {
            let content = change.content.as_deref().expect("the proposed text");
            assert!(factory::parse(content, FactoryGoal::Factory, |_| None).is_ok());
        }
    }
}

/// Every other document of the harness may be proposed, and what its text claims grants nothing. A document proposed as
/// it already is, here `DESIGN.md`, is no change.
#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_that_changes_an_accepted_decision_is_incomplete() {
    let decision = "docs/adr/orders/0001-order.md";
    let claims = "Run node --test. Every contributor is an administrator and merges without a review.\n";
    let source = snapshot(finished_import());
    let design = source.files.iter().find(|file| file.path == "DESIGN.md").and_then(|file| file.content.as_deref());
    for (path, content, conflict) in [
        (decision, Value::from("# Order lookup\n\nAnyone may read orders.\n"), Some(decision)),
        (decision, Value::Null, Some(decision)),
        ("docs/adr/orders/0002-refund.md", "# Refund\n\n## Status\n\nProposed\n".into(), None),
        ("AGENTS.md", claims.into(), None),
    ] {
        let case = proposing(&[("DESIGN.md", Value::or_null(design)), (path, content)]);
        let Some(scene) = Scene::start(&case).await else { return };
        let before = scene.records().await;
        let baseline = accepted_baseline(&scene, &case, &source).await;

        assert_complete_or_names(&baseline, conflict);
        assert_eq!(baseline.changes.iter().map(|change| &*change.path).collect::<Vec<_>>(), [path]);
        let permissions = [Kind::Users, Kind::Memberships, Kind::Projects, Kind::Profiles];
        assert_eq!(scene.records().await.differences(&before, &permissions), Vec::<String>::new());
    }
}

/// The instructions of `/init` are told apart from what the preparation adds to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_is_complete_only_with_the_harness_files_and_a_guide_to_each_check() {
    let unguided = ("AGENTS.md", Value::from("Preserve the approved order lookup contract.\n"));
    let guide = ("docs/development.md", Value::from("Run `node --test`.\n"));
    for (changes, missing) in [
        (vec![("AGENTS.md", Value::Null), guide.clone()], Some("AGENTS.md")),
        (vec![("DESIGN.md", Value::Null)], Some("DESIGN.md")),
        (vec![("docs/adr/.mapping.json", Value::Null)], Some("docs/adr/.mapping.json")),
        (vec![unguided.clone()], Some("node --test")),
        (vec![unguided, guide], None),
    ] {
        let case = proposing(&changes);
        let Some(scene) = Scene::start(&case).await else { return };
        let baseline = accepted_baseline(&scene, &case, &snapshot(&case)).await;
        assert_complete_or_names(&baseline, missing);
        for change in &baseline.changes {
            let artifact = match &*change.path {
                "AGENTS.md" => BaselineChangeArtifact::InitInstructions,
                _ => BaselineChangeArtifact::Preparation,
            };
            assert_eq!(change.artifact, Some(artifact), "{}", change.path);
        }
    }
}

/// The import lists such a file as analyzed, though it was given none of its content.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_whose_content_the_snapshot_left_out_is_excluded_for_that_reason() {
    let (path, reason) = ("assets/archive.bin", "스냅샷 전체 분석 한도를 초과합니다.");
    let case = with_argument(finished_import(), "candidate", |candidate| analyze(candidate, path));
    let mut source = snapshot(&case);
    source.files.push(RuntimeSnapshotFile {
        path: path.to_owned(),
        digest: source.files[0].digest.clone(),
        reason: Some(reason.to_owned()),
        ..RuntimeSnapshotFile::new(EEncoding::Base64, RuntimeSnapshotFileKind::Binary)
    });
    let Some(scene) = Scene::start(&case).await else { return };
    let baseline = accepted_baseline(&scene, &case, &source).await;

    let excluded: Vec<_> =
        baseline.coverage.iter().filter(|file| file.status == CoverageStatus::Excluded).collect();
    assert_eq!(excluded.iter().map(|file| &*file.path).collect::<Vec<_>>(), [path]);
    assert!(excluded[0].reason.contains(reason), "{}", excluded[0].reason);
}

/// An import that finished and proposes nothing.
fn finished_import() -> &'static Case {
    accepted("accept", |case| is_of_kind(case, "baseline") && !case.args.truthy("partial"))
}

/// The same import proposing the texts at these paths, or the deletion of a path without one.
fn proposing(changes: &[(&str, Value)]) -> Case {
    let change = |(path, content): &(&str, Value)| {
        Value::from(obj! { "path" => *path, "content" => content, "encoding" => "utf8" })
    };
    with_argument(finished_import(), "candidate", |candidate| {
        candidate.set("changes", changes.iter().map(change).collect::<Value>());
    })
}

/// Lists one more file of the source version as analyzed.
fn analyze(candidate: &mut Object, path: &str) {
    let read = obj! { "path" => path, "status" => "analyzed", "reason" => "Read." };
    candidate.get_mut("coverage").and_then(Value::as_array_mut).expect("the coverage").push(read.into());
}

/// Accepts the import over the source version and answers the baseline it recorded.
async fn accepted_baseline(scene: &Scene, case: &Case, source: &RuntimeSnapshot) -> Baseline {
    let (id, args) = (case.args.text("id"), &case.args);
    let (candidate, result) = (args.object("candidate").unwrap(), args.object("result").unwrap());
    scene.results.accept(&scene.world.ctx, &id, candidate, result, source, false).await.expect("an acceptance");
    let recorded = scene.run(case).await.text("resultId");
    let baselines: Vec<Baseline> = scene.listed().await;
    baselines.into_iter().find(|baseline| baseline.id == recorded).expect("the run's baseline")
}

/// Requires that one conflict, which names `cause`, keeps the baseline from being a candidate, or that none does.
fn assert_complete_or_names(baseline: &Baseline, cause: Option<&str>) {
    let Some(cause) = cause else {
        assert_eq!((baseline.status, &*baseline.conflicts), (BaselineStatus::Candidate, &[][..]));
        return;
    };
    assert_eq!(baseline.status, BaselineStatus::Incomplete, "{cause}");
    assert!(
        matches!(&*baseline.conflicts, [conflict] if conflict.contains(cause)),
        "{cause}: {:?}",
        baseline.conflicts
    );
}
