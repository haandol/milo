//! The adoption and renewal of baselines and business models as recorded.

use std::fmt::Write;

use cstore::{Baseline, Document, Ontology, Project};
use futures::StreamExt;
use futures::future::join_all;
use jsjson::{Object, Value};
use replaytest::failure;
use store::Kind;

use crate::branch_renewals::{OVER_OTHER_COMMITS, assert_waits};
use crate::recorded_baselines::{Audit, Scene, recorded_call, recorded_calls, with_file_at};
use crate::support::{World, sorted};

/// How many calls are made at once, each in a world of its own.
const PARALLEL: usize = 8;

#[tokio::test(flavor = "multi_thread")]
async fn every_call_adopts_refuses_or_waits_as_recorded() {
    let calls = recorded_calls().iter().filter(|call| {
        let scenario = call.text("scenario");
        OVER_OTHER_COMMITS.iter().all(|(renewed, _)| *renewed != scenario)
    });
    let differences: Vec<String> =
        futures::stream::iter(calls.map(replay)).buffer_unordered(PARALLEL).concat().await;
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// How the outcome, the records it leaves, its audit entries, its reads or the requests it sends back differ from the
/// recorded ones.
pub async fn replay(recorded: &Object) -> Vec<String> {
    let Some(scene) = Scene::of(recorded).await else { return Vec::new() };
    let (call, world) = (&scene.call, &scene.world);
    let mut differences = String::new();
    let mut differ = |what: &str, got: &str, want: &str| {
        if got != want {
            writeln!(differences, "{}: {what}\n got {got}\nwant {want}", recorded.text("scenario")).unwrap();
        }
    };
    let got = match scene.perform().await {
        Ok(record) => Value::or_null(record).to_json(),
        Err(error) => failure(&error),
    };
    let want = call.outcome.error.clone().unwrap_or_else(|| call.outcome.result.to_json());
    differ("outcome", &got, &want);

    for (kind, records) in call.after.iter() {
        let records = records.as_array().expect("the kind's records").iter();
        let kind = &*kind.lossy();
        differ(kind, &stored(world, kind).await, &sorted(records.map(Value::to_json)).join("\n"));
    }
    let is_own = |entry: &&Audit| entry.action.starts_with("baseline.") || entry.action.starts_with("ontology.");
    let audit = call.audit.iter().filter(is_own).map(|entry| {
        format!("{} {} {} {} {}", entry.project_id, entry.actor_id, entry.action, entry.target_id, entry.at)
    });
    differ("audit entries", &world.audits().await.join("\n"), &audit.collect::<Vec<String>>().join("\n"));

    let sent_back =
        if call.adopts_meaning() { format!("{} {}", call.project_id, call.actor) } else { String::new() };
    differ("confirmations sent back", &scene.reconfirmed.lock().unwrap().join("\n"), &sent_back);
    let repository = world.provider.repository();
    let unknown = repository.reads.iter().filter(|sha| !repository.snapshots.contains_key(*sha));
    differ("snapshots the recorded call did not read", &unknown.cloned().collect::<Vec<String>>().join("\n"), "");
    if differences.is_empty() { Vec::new() } else { vec![differences] }
}

async fn stored(world: &World, kind: &str) -> String {
    let texts = match kind {
        Baseline::NAME => world.texts::<Baseline>().await,
        Project::NAME => world.texts::<Project>().await,
        Ontology::NAME => world.texts::<Ontology>().await,
        kind => panic!("the recorded kind {kind}"),
    };
    texts.join("\n")
}

#[tokio::test(flavor = "multi_thread")]
async fn an_adoption_keeps_the_reviewed_revision() {
    let Some(scene) = Scene::of(recorded_call("adopts exactly the reviewed tree")).await else { return };
    let adopted = scene.perform().await.expect("an adoption").expect("a baseline");
    let (id, project_id) = (&scene.call.id, &scene.call.project_id);
    let World { ctx, store, .. } = &scene.world;
    let revisions = store.revisions(ctx, Kind::Baselines, id, project_id, 0, 10).await.expect("the revisions");
    let revisions: Vec<Object> = revisions.iter().map(|record| record.object().expect("a record")).collect();
    assert_eq!(revisions.len(), 2);
    assert_eq!((revisions[0].text("status"), &revisions[1]), ("awaiting_merge".to_owned(), &adopted));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_candidate_does_not_read_the_source_again() {
    let recorded = recorded_call("waits when the merge contains other changes");
    let call = with_file_at(recorded, "docs/outside.md", "docs/adr/outside.md");
    let Some(scene) = assert_waits(&call).await else { return };
    let reads = scene.world.provider.repository().reads.len();
    assert!(reads > 0);
    for _ in 0..10 {
        assert_eq!(scene.perform().await.expect("a judgement"), None);
    }
    assert_eq!(scene.world.provider.repository().reads.len(), reads);
}

#[tokio::test(flavor = "multi_thread")]
async fn renewals_at_once_adopt_one_time() {
    let Some(scene) = Scene::of(recorded_call("renews the adopted tree plus the merged Milo change")).await else {
        return;
    };
    let mut adopted = 0;
    for renewal in join_all((0..4).map(|_| scene.perform())).await {
        match renewal {
            Ok(renewal) => adopted += usize::from(renewal.is_some()),
            Err(error) => assert_eq!(failure(&error), "conflict"),
        }
    }
    assert_eq!(adopted, 1);
    let audits = scene.world.audits().await;
    assert_eq!(audits.len(), 1, "{audits:?}");
    assert!(audits[0].contains(" baseline.renewed "), "{audits:?}");
}
