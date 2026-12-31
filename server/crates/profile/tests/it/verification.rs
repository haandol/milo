//! What a baseline run verifies of a factory definition, and what its candidate records.

use base::Result;
use cruntime::{
    Check, FactoryVerificationInput, FactoryVerificationInputSource, FactoryVerificationOutput, HookResult,
};
use cstore::{BaselineFactoryVerificationSource, Run};
use ctx::Ctx;
use futures::future::BoxFuture;
use jsjson::{Object, Value, obj};
use platform::StateStore;
use profile::{
    AcceptedVerification, PlannedVerification, VerificationPlan, accepted_factory_verification,
    factory_verification_plan, same_check,
};
use store::atomic;
use storetest::Document;

use crate::support::{World, document, objects, read, recording};

fn recorded() -> &'static Object {
    recording().object("verification").expect("the recorded verifications")
}

/// A project with the revisions of its draft that were kept.
async fn world() -> Option<World> {
    let mut part = recorded().clone();
    let state = part.object_mut("state").expect("a state");
    state.delete("factoryDrafts");
    let world = World::of(&part).await?;
    let revisions: Vec<Document> =
        objects(recorded(), "revisions").map(|revision| document("factoryDrafts", revision)).collect();
    for revision in revisions {
        world.table.write(&[revision]).await;
    }
    Some(world)
}

/// The case's run, of which only what the verification reads was recorded.
fn run(case: &Object) -> Run {
    read(&case.object("run").expect("a run").clone().with("status", "running").into())
}

fn plan_object(plan: Option<&VerificationPlan>) -> Value {
    match plan {
        None => Value::Null,
        Some(VerificationPlan::Verify(plan)) => {
            obj! { "kind" => "verify", "text" => &plan.text, "input" => plan.input_object() }.into()
        }
        Some(VerificationPlan::Invalid { source, digest, problems }) => obj! {
            "kind" => "invalid", "source" => source.as_str(), "digest" => digest, "problems" => &**problems,
        }
        .into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn each_run_verifies_the_definition_as_recorded() {
    let Some(world) = world().await else { return };
    for case in objects(recorded(), "plans") {
        let (run, snapshot) = (run(case), read(case.member("snapshot")));
        let plan = factory_verification_plan(&world.ctx, &*world.context.store, &run, &snapshot).await;
        let plan = plan_object(plan.expect("a plan").as_ref());
        assert_eq!(plan.to_json(), case.member("plan").to_json(), "{}", case.text("name"));
    }
}

/// What a run keeps of a preparation step: its redacted output, cut to 4,000 UTF-16 code units.
fn keep<'a>(
    ctx: &'a Ctx,
    store: &'a dyn StateStore,
    project_id: &'a str,
    hook: &'a HookResult,
) -> BoxFuture<'a, Result<Option<cstore::HookResult>>> {
    Box::pin(async move {
        if hook.duration_ms < 0 {
            return Ok(None);
        }
        let output = store.redact(ctx, project_id, &hook.output).await?;
        let kept = obj! {
            "hook" => hook.hook.as_str(), "status" => hook.status.as_str(), "durationMs" => hook.duration_ms,
            "output" => js::prefix_utf16(&output, 4_000),
        };
        Ok(Some(jsjson::from_value(kept.into())?))
    })
}

fn accepted_object(accepted: &AcceptedVerification) -> Object {
    let registered =
        accepted.registered.iter().map(|check| obj! { "name" => &check.name, "command" => &*check.command });
    obj! {
        "verification" => Value::or_null(accepted.verification.as_ref()),
        "change" => Value::or_null(accepted.change.as_ref()),
        "registered" => registered.collect::<Value>(),
        "conflicts" => accepted.conflict.into_iter().collect::<Value>(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_candidate_records_the_verification_as_recorded() {
    let Some(world) = world().await else { return };
    let store = &*world.context.store;
    for case in objects(recorded(), "accepted") {
        let (run, snapshot) = (&run(case), &read(case.member("snapshot")));
        let output = &read::<Option<FactoryVerificationOutput>>(case.member("output"));
        let accepted = atomic(store, &world.ctx, |ctx| async move {
            accepted_factory_verification(&ctx, store, run, snapshot, output.as_ref(), keep).await
        });
        let accepted = accepted_object(&accepted.await.expect("an accepted verification"));
        assert_eq!(accepted.to_json(), case.member("accepted").to_json(), "{}", case.text("name"));
    }
}

fn check(name: &str, command: &[&str]) -> Check {
    Check {
        name: name.to_owned(),
        command: command.iter().map(ToString::to_string).collect(),
        kind: None,
        timeout_ms: None,
    }
}

#[test]
fn a_check_is_the_same_with_the_same_name_and_command() {
    let test = check("test", &["node", "--test"]);
    assert!(same_check(&test, &check("test", &["node", "--test"])));
    assert!(!same_check(&test, &check("test", &["node", "--test", "x"])));
    assert!(!same_check(&test, &check("unit", &["node", "--test"])));
}

#[test]
fn the_runner_receives_a_check_with_the_time_limit_it_declares() {
    let limited = Check { timeout_ms: Some(300_000), ..check("e2e", &["npm", "run", "e2e"]) };
    let plan = PlannedVerification {
        text: String::new(),
        source: BaselineFactoryVerificationSource::Repository,
        input: FactoryVerificationInput {
            digest: "d".to_owned(),
            checks: vec![limited, check("unit", &["npm", "test"])],
            ..FactoryVerificationInput::new(FactoryVerificationInputSource::Repository)
        },
    };
    let expected = concat!(
        r#"{"source":"repository","digest":"d","checks":[{"name":"e2e","command":["npm","run","e2e"],"timeoutMs":300000},"#,
        r#"{"name":"unit","command":["npm","test"]}]}"#,
    );
    assert_eq!(plan.input_object().to_json(), expected);
}
