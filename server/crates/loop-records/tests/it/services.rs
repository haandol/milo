//! The recorded calls of the loop's own services, made again over a store that holds the same records.

use std::sync::Arc;

use base::Result;
use cstore::{Document, FactoryDefinitionRecord, Project, Run};
use jsjson::{Object, Value, obj};
use loop_records::{
    FactoryLoopDefinitions, Holder, InProgress, ProfileSwitch, improvement_batch_of, improvement_progress,
    kept_cases, record_deactivations, unsettled_publications,
};
use platform::{Context, Dependencies};
use profile::{LoopObserver, SharedReads, factory_loop_record_id};
use records::{Entry, required, stored};
use replaytest::{Answer, Case, RecordedSource, SourceCall, Time, World, probe_result, replay};
use store::{Credential, atomic};

use crate::support::CALLS;

/// The calls of this crate. The others of the recording are those of the comparisons a batch waits for.
const OWN: [&str; 8] = [
    "activate",
    "batchesDeactivated",
    "improvementBatchOf",
    "improvementInProgress",
    "improvementProgress",
    "keptCases",
    "observe",
    "unsettledPublications",
];

#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let is_own = |case: &Case| OWN.contains(&case.call.as_str());
    let differences = replay(&CALLS, is_own, |dependencies| dependencies, call).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Makes one recorded call on the services.
async fn call(case: &Case, world: &World) -> Result<Answer> {
    let World { ctx, store, context, .. } = world;
    let store = &**store;
    let args = &case.args;
    let project_id = &args.text("projectId");
    let answer = match case.call.as_str() {
        "observe" => {
            let admin = args.object("admin").expect("an administrator").text("id");
            let shared = shared_reads(case, world).await;
            let read_before = args.member("readBefore").member("record").as_object();
            let previous = read_before.map(entry::<FactoryDefinitionRecord>);
            let definitions = FactoryLoopDefinitions::new(context.clone());
            definitions.observe(ctx, &admin, project_id, &shared, previous).await?;
            stored_record(stored::<FactoryDefinitionRecord>(ctx, store, &factory_loop_record_id(project_id)).await?)
        }
        "activate" => {
            let definition_id = &args.text("definitionId");
            let expected = args.number("expected").expect("a revision");
            let definitions = FactoryLoopDefinitions::new(context.clone());
            let project = definitions.activate(ctx, &case.actor_id(), project_id, definition_id, expected).await?;
            project.object().into()
        }
        "batchesDeactivated" => {
            let [from, to, actor_id] = &["from", "to", "actorId"].map(|name| args.text(name));
            let switch = ProfileSwitch { project_id, from, to, actor_id };
            atomic(store, ctx, |ctx| async move { record_deactivations(&ctx, context, switch).await }).await?;
            Value::Null
        }
        "improvementBatchOf" => {
            stored_record(improvement_batch_of(ctx, store, project_id, &args.text("evolutionId")).await?)
        }
        "improvementInProgress" => open_word(improvement_progress(ctx, store, project_id).await?.open),
        "improvementProgress" => {
            let progress = improvement_progress(ctx, store, project_id).await?;
            let taken = progress.taken.iter().map(|(key, holder)| (key.as_str(), holder_word(*holder)));
            obj! { "open" => open_word(progress.open), "taken" => taken.collect::<Object>() }.into()
        }
        "keptCases" => {
            let kept = kept_cases(ctx, store, project_id).await?;
            obj! { "caseIds" => kept.case_ids, "casesLeftOut" => kept.left_out }.into()
        }
        "unsettledPublications" => {
            let run = entry::<Run>(args.object("run").expect("a run"));
            let operations = unsettled_publications(ctx, store, &run.value).await?;
            operations.iter().map(|operation| operation.object()).collect()
        }
        call => panic!("an unknown call {call}"),
    };
    Ok(Answer::Given(answer))
}

fn entry<T: Document>(record: &Object) -> Entry<T> {
    Entry::read(record.to_json().into()).expect("a recorded record")
}

fn stored_record<T: Document>(record: Option<Entry<T>>) -> Value {
    Value::or_null(record.map(|record| record.object().clone()))
}

fn open_word(open: Option<InProgress>) -> Value {
    Value::or_null(open.map(|open| match open {
        InProgress::Batch => "batch",
        InProgress::Pattern => "pattern",
    }))
}

fn holder_word(holder: Holder) -> &'static str {
    match holder {
        Holder::Batch => "batch",
        Holder::Pattern => "pattern",
        Holder::Administrator => "administrator",
    }
}

/// What another observation of the pass had read when the recorded call began: the source and the snapshots.
async fn shared_reads(case: &Case, world: &World) -> SharedReads {
    let shared = SharedReads::default();
    let recorded = case.args.member("shared");
    if let Some(source) = recorded.member("source").as_object() {
        shared.set_source(probe_result(source.into()));
    }
    let Some(snapshots) = recorded.member("snapshots").as_object().filter(|snapshots| !snapshots.is_empty()) else {
        return shared;
    };
    let World { ctx, store, .. } = world;
    let project = required::<Project>(ctx, &**store, &case.args.text("projectId")).await.expect("the project");
    let answers = snapshots.iter().map(|(sha, snapshot)| SourceCall {
        operation: "snapshot".to_owned(),
        connection: Object::new(),
        credential: Credential::default(),
        input: vec![sha.into()],
        answer: snapshot.clone(),
        failure: None,
        now: case.now,
    });
    let earlier = Context::new(Dependencies {
        source: Some(Arc::new(RecordedSource::new(answers.collect(), Time::new(case.now)))),
        origins: case.origins.clone(),
        ..Dependencies::new(store.clone())
    });
    let earlier = earlier.expect("the context of the observation before");
    for sha in snapshots.keys() {
        shared.snapshot(ctx, &earlier, &project.value, &sha.lossy()).await.expect("a recorded snapshot");
    }
    shared
}
