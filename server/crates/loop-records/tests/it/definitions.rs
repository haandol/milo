//! What an observation records of the loop's definition where no recorded call shows it.

use cstore::{FactoryDefinitionRecord, FactoryDefinitionRecordStatus as Status, FactoryLoopDefinition, Project};
use domain::{Code, Failure};
use factory::LOOP_PATH;
use jsjson::{Object, Value};
use loop_records::{FactoryLoopDefinitions, active_definition};
use profile::{LoopObserver, SharedReads, factory_loop_record_id};
use records::{Entry, listed, required};
use replaytest::{Case, World};

use crate::support::CALLS;

const ACTIVATION: &str =
    "turns a merged definition into a candidate that applies only once an administrator activates it";

/// The observation of the definition the project has activated, with the file as `edit` leaves it.
fn observation(edit: impl FnOnce(&mut Object)) -> Case {
    let mut case = CALLS.find(ACTIVATION, "observe", 2).clone();
    let snapshot = case.source.iter_mut().find(|call| call.operation == "snapshot").expect("a snapshot");
    let files = snapshot.answer.as_object_mut().and_then(|snapshot| snapshot.get_mut("files"));
    let files = files.and_then(Value::as_array_mut).expect("the files").iter_mut();
    let mut files = files.filter_map(Value::as_object_mut);
    let file = files.find(|file| file.text("path") == LOOP_PATH).expect("the definition");
    file.set("digest", "digest-of-the-change");
    edit(file);
    case
}

/// Makes the observation and answers what is recorded before and after it.
async fn observe(world: &World, case: &Case) -> [Entry<FactoryDefinitionRecord>; 2] {
    let World { ctx, store, context, .. } = world;
    let project_id = &case.args.text("projectId");
    let admin_id = &case.args.object("admin").expect("an administrator").text("id");
    let record_id = &factory_loop_record_id(project_id);
    let recorded = || required(ctx, &**store, record_id);
    let before = recorded().await.expect("the earlier record");
    let definitions = FactoryLoopDefinitions::new(context.clone());
    definitions.observe(ctx, admin_id, project_id, &SharedReads::default(), None).await.expect("an observation");
    [before, recorded().await.expect("the record")]
}

async fn definition_ids(world: &World) -> Vec<String> {
    let definitions =
        listed::<FactoryLoopDefinition>(&world.ctx, &*world.store, None).await.expect("the definitions");
    definitions.into_iter().map(|definition| definition.value.id).collect()
}

#[tokio::test]
async fn a_change_of_the_operational_settings_alone_applies_at_once() {
    let case = observation(|file| {
        let text = file.text("content");
        let changed = text.replace("stall_timeout_ms: 120000", "stall_timeout_ms: 180000");
        assert_ne!(changed, text);
        file.set("content", changed);
    });
    let Some(world) = World::start(&CALLS, &case, |dependencies| dependencies).await else { return };
    let ids = definition_ids(&world).await;
    let [before, record] = observe(&world, &case).await;
    assert_eq!(record.value.status, Status::Applied);
    assert_eq!(record.value.profile_id.as_ref(), record.value.active_profile_id.get());
    let stall = |record: &Entry<FactoryDefinitionRecord>| {
        record.object().member("operations").member("stallMs").as_number()
    };
    assert_eq!((stall(&before), stall(&record)), (Some(120_000.0), Some(180_000.0)));
    assert_eq!(definition_ids(&world).await, ids);
}

#[tokio::test]
async fn a_definition_that_cannot_be_kept_is_invalid_without_a_candidate_and_leaves_the_settings_in_effect() {
    let cases = [
        ("no text", observation(|file| drop(file.delete("content")))),
        (
            "a secret of the project",
            observation(|file| {
                file.set("content", format!("{}\nUse fixture-source-secret.\n", file.text("content")));
            }),
        ),
    ];
    for (name, case) in cases {
        let Some(world) = World::start(&CALLS, &case, |dependencies| dependencies).await else { return };
        let ids = definition_ids(&world).await;
        let [before, record] = observe(&world, &case).await;
        assert_eq!(record.value.status, Status::Invalid, "{name}");
        assert_eq!((record.value.problems.len(), &record.value.profile_id), (1, &None), "{name}");
        assert_eq!(record.object().member("operations"), before.object().member("operations"), "{name}");
        assert!(!record.object().to_json().contains("fixture-source-secret"), "{name}");
        assert_eq!(definition_ids(&world).await, ids, "{name}");
    }
}

#[tokio::test]
async fn a_definition_is_activated_only_at_the_project_revision_the_administrator_saw() {
    let case = CALLS.find(ACTIVATION, "activate", 1);
    let Some(world) = World::start(&CALLS, case, |dependencies| dependencies).await else { return };
    let World { ctx, store, context, .. } = &world;
    let [project_id, definition_id] = &["projectId", "definitionId"].map(|name| case.args.text(name));
    let project = async || required::<Project>(ctx, &**store, project_id).await.expect("the project");
    let before = project().await;
    let stale = before.value.revision - 1.0;
    let definitions = FactoryLoopDefinitions::new(context.clone());
    let refused = definitions.activate(ctx, &case.actor_id(), project_id, definition_id, stale).await.unwrap_err();
    assert_eq!(refused.find::<Failure>().map(|failure| failure.code), Some(Code::Conflict));
    assert_eq!(project().await.object().to_json(), before.object().to_json());
    assert!(world.audits().await.is_empty());
}

/// The product's active profile stays what it was all along.
#[tokio::test]
async fn an_administrator_selects_a_later_definition_over_the_active_one_and_rolls_back_to_the_earlier() {
    let case = observation(|file| {
        file.set("content", format!("{}\nPropose one change at a time.\n", file.text("content")));
    });
    let Some(world) = World::start(&CALLS, &case, |dependencies| dependencies).await else { return };
    let World { ctx, store, context, .. } = &world;
    let (project_id, definitions) = (&case.args.text("projectId"), FactoryLoopDefinitions::new(context.clone()));
    let project = async || required::<Project>(ctx, &**store, project_id).await.expect("the project").value;
    let active = async || {
        let active = active_definition(ctx, &**store, &project().await).await.expect("the store's answer");
        active.expect("an active definition").value
    };
    let (first, product) = (active().await, project().await.profile_id);

    let [_, record] = observe(&world, &case).await;
    let candidate = record.value.profile_id.expect("a candidate");
    assert_eq!((record.value.status, active().await.id), (Status::Proposed, first.id.clone()));
    for selected in [&candidate, &first.id] {
        let revision = project().await.revision;
        definitions.activate(ctx, "admin", project_id, selected, revision).await.expect("an activation");
        assert_eq!((&active().await.id, &project().await.profile_id), (selected, &product));
    }
    assert_eq!(active().await, first);
}
