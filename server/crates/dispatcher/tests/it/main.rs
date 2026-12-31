//! The program as it is started, in an environment without the settings it needs.

use std::time::Duration;

use tokio::process::Command;

fn dispatcher() -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_dispatcher"));
    program.env_clear().env("MILO_DATA_DIR", "/nowhere");
    program
}

const LOGGED: &str = r#""msg":"milo_control_step_failed","entry":"dispatch","code":"not_ready"}"#;

#[tokio::test]
async fn an_invocation_fails_with_a_category_alone() {
    let event = r#"{"scheduledAt":"2026-01-02T03:04:00Z"}"#;
    let (told, output) = lambda::testing::invoke(&mut dispatcher(), &[event, event], Duration::from_secs(60)).await;
    let log = String::from_utf8(output.stderr).unwrap();
    for (request, number) in told.iter().zip(0..2) {
        assert_eq!(request.uri().path(), format!("/2018-06-01/runtime/invocation/id-{number}/error"));
        assert_eq!(request.body(), r#"{"errorType":"ControlStepFailure","errorMessage":"not_ready"}"#);
    }
    assert_eq!((told.len(), log.matches(LOGGED).count()), (2, 2), "{log}");
}

#[tokio::test]
async fn outside_lambda_one_pass_runs() {
    let ended = dispatcher().output().await.unwrap();
    let log = String::from_utf8(ended.stderr).unwrap();
    assert_eq!((ended.status.code(), ended.stdout.len()), (Some(1), 0), "{log}");
    assert_eq!(log.matches(LOGGED).count(), 1, "{log}");
    assert!(log.ends_with("}\nThe dispatcher pass failed (not_ready).\n"), "{log}");
}
