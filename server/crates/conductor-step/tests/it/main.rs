//! The program as it is started, in an environment without the settings it needs.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

fn conductor_step() -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_conductor-step"));
    program.env_clear().env("MILO_DATA_DIR", "/nowhere");
    program
}

const LOGGED: &str = r#""msg":"milo_control_step_failed","entry":"advance","code":"not_ready"}"#;

#[tokio::test]
async fn an_invocation_fails_with_a_category_alone() {
    let event = r#"{"runId":"run-1","conductor":1,"loop":0}"#;
    let (told, output) = lambda::testing::invoke(&mut conductor_step(), &[event], Duration::from_secs(60)).await;
    let log = String::from_utf8(output.stderr).unwrap();
    let [failure] = told.as_slice() else { panic!("{} answers\n{log}", told.len()) };
    assert_eq!(failure.uri().path(), "/2018-06-01/runtime/invocation/id-0/error");
    assert_eq!(failure.body(), r#"{"errorType":"ControlStepFailure","errorMessage":"not_ready"}"#);
    assert_eq!(log.matches(LOGGED).count(), 1, "{log}");
}

#[tokio::test]
async fn outside_lambda_the_event_is_the_standard_input() {
    let ended = conductor_step().stdin(Stdio::null()).output().await.unwrap();
    let log = String::from_utf8(ended.stderr).unwrap();
    assert_eq!((ended.status.code(), ended.stdout.len()), (Some(1), 0), "{log}");
    assert!(log.ends_with("}\nThe conductor step failed (not_ready).\n"), "{log}");

    // A directory cannot be read.
    let directory = std::fs::File::open("/").unwrap();
    let ended = conductor_step().stdin(directory).output().await.unwrap();
    assert_eq!(ended.status.code(), Some(1));
    assert_eq!(String::from_utf8(ended.stderr).unwrap(), "The event could not be read.\n");
}
