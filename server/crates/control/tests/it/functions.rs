//! The Lambda functions: what each event starts, and what a failure says.

use std::sync::Arc;

use base::{Result, err};
use control::{ConductorFunction, Dispatcher, Status, Stepper, answered};
use control_testkit::{
    Lines, MACHINE, World, assert_holds, execution_arn, execution_change, execution_end, on_paused_clock,
};
use ctx::Ctx;
use domain::Code;
use futures::FutureExt;
use jsjson::{Object, obj};
use lambda::Failure;
use logging::Log;
use persistence::Environment;
use storetest::Table;

const ANNOUNCEMENT: &[u8] =
    br#"{"source":"milo.control","detail-type":"Milo state changed","detail":{"version":1}}"#;
const PROVIDER_FAILURE: &str = "User: arn:aws:sts::123456789012:assumed-role/milo-worker/step is not authorized to \
                                perform: secretsmanager:GetSecretValue";

fn failure(code: &str) -> Failure {
    Failure::new("ControlStepFailure", code)
}

/// Asserts that the function logged one failure of this code, and nothing of what the provider said.
#[track_caller]
fn assert_logged(lines: &Lines, entry: &str, code: &str) {
    let logged = lines.take();
    let [line] = &*logged else { panic!("one line: {logged:?}") };
    assert_holds(
        line,
        &[
            ("level", "ERROR".into()),
            ("msg", "milo_control_step_failed".into()),
            ("entry", entry.into()),
            ("code", code.into()),
        ],
    );
    assert_eq!(line.keys().count(), 5, "with its time: {line:?}");
}

async fn fails_with(error: impl Fn() -> Result<String>) -> (Failure, Lines) {
    let lines = Lines::new();
    let answer = answered("advance", &lines.log(), async { error() }).await;
    (answer.unwrap_err(), lines)
}

#[tokio::test]
async fn a_failure_of_a_provider_is_reported_by_its_category_only() {
    let (reported, lines) = fails_with(|| Err(err!("{PROVIDER_FAILURE}"))).await;
    assert_eq!(reported, failure("internal_error"));
    assert_logged(&lines, "advance", "internal_error");
}

#[tokio::test]
async fn a_public_failure_keeps_its_category_and_an_answer_passes_unchanged() {
    let (reported, lines) = fails_with(|| Err(Code::ProviderUnavailable.into())).await;
    assert_eq!(reported, failure("provider_unavailable"));
    assert_logged(&lines, "advance", "provider_unavailable");

    let lines = Lines::new();
    let answer = answered("dispatch", &lines.log(), async { Ok(Status::Standby.to_json()) }).await;
    assert_eq!(answer.unwrap(), r#"{"status":"standby"}"#);
    assert!(lines.take().is_empty());
}

#[tokio::test]
async fn a_panic_is_an_internal_error() {
    let (reported, lines) = fails_with(|| panic!("{PROVIDER_FAILURE}")).await;
    assert_eq!(reported, failure("internal_error"));
    assert_logged(&lines, "advance", "internal_error");
}

/// The conductor's function of a container that started on the world's services.
fn conductor_function(world: &World, log: Log) -> ConductorFunction {
    let conductors = world.conductors.clone();
    let stepper = Stepper {
        services: world.services.clone(),
        conductors: conductors.clone(),
        state_machine_arn: MACHINE.to_owned(),
    };
    let dispatcher = Dispatcher {
        application: world.application(),
        conductors,
        announce: Arc::new(|_| async { Ok(()) }.boxed()),
    };
    ConductorFunction::started(stepper, dispatcher, log)
}

#[test]
fn a_conductors_end_and_an_announcement_each_run_a_pass_and_any_other_event_is_a_step() {
    on_paused_clock(async || {
        let Some(world) = World::new(1_795_677_360_000, |all| all).await else { return };
        let lines = Lines::new();
        let function = conductor_function(&world, lines.log());
        for (event, passed) in [(execution_end("conductor-1"), 1), (ANNOUNCEMENT.to_vec(), 2)] {
            let answer = function.answer(&world.ctx, &event).await;
            assert_eq!(answer.unwrap(), r#"{"status":"dispatched"}"#);
            assert_eq!(world.leases.taken(), passed);
        }
        // The end of another machine's execution is no step event, so it is refused.
        let another = MACHINE.replace("milo-conductor", "another");
        let of_another = obj! {
            "stateMachineArn" => &another, "executionArn" => execution_arn("conductor-1", &another),
        };
        let answer = function.answer(&world.ctx, &execution_change(of_another, Object::new())).await;
        assert_eq!(answer.unwrap_err(), failure("internal_error"));
        assert_logged(&lines, "advance", "internal_error");
        // A run the store does not hold has no work left for its conductor.
        let step = br#"{"runId":"run-1","conductor":"conductor-1","loop":0}"#;
        let answer = function.answer(&world.ctx, step).await;
        assert_eq!(
            answer.unwrap(),
            r#"{"runId":"run-1","conductor":"conductor-1","loop":1,"next":"end","until":null}"#
        );
        assert_eq!(world.leases.taken(), 2);
    });
}

/// On the system's clock: these stores are the ones a container opens, whose calls take time.
#[tokio::test]
async fn a_container_starts_again_after_a_failed_start_and_keeps_what_started() {
    let Some(table) = Table::named().await else { return };
    table::create(&Ctx::background(), &table::local_client(&storetest::endpoint(), "us-east-1"), &table.name)
        .await
        .unwrap();
    let home = tempfile::tempdir().unwrap();
    let data = home.path().join("data");
    let environment = Environment::from_iter([
        ("MILO_DATA_DIR", data.to_str().unwrap()),
        ("MILO_DYNAMODB_ENDPOINT", &storetest::endpoint()),
        ("MILO_TABLE", &table.name),
        ("MILO_CONDUCTOR_STATE_MACHINE_ARN", MACHINE),
    ]);
    let function = ConductorFunction::new(environment, Lines::new().log());
    let ctx = Ctx::background();
    // The installation's keys are not there yet.
    assert_eq!(function.answer(&ctx, ANNOUNCEMENT).await.unwrap_err(), failure("not_ready"));
    std::fs::create_dir(&data).unwrap();
    for secret in ["data-key", "runtime-token"] {
        std::fs::write(data.join(secret), "5".repeat(64)).unwrap();
    }
    assert_eq!(function.answer(&ctx, ANNOUNCEMENT).await.unwrap(), r#"{"status":"dispatched"}"#);
    std::fs::remove_dir_all(&data).unwrap();
    assert_eq!(function.answer(&ctx, ANNOUNCEMENT).await.unwrap(), r#"{"status":"dispatched"}"#);
}
