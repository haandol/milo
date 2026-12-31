//! Programs as they are started: a test that needs a process of its own runs this test program again, with only one of the
//! ignored tests below.

use std::hint::black_box;
use std::process::Output;
use std::time::Duration;

use lambda::{Answer, Failure};
use tokio::process::Command;

/// More than the stack a thread has by default.
const LARGE: usize = 5 * 1024 * 1024 / 2;

async fn large(byte: u8) -> usize {
    let kept = black_box([byte; LARGE]);
    tokio::task::yield_now().await;
    kept.iter().filter(|kept| **kept == byte).count()
}

/// This test program as the program `name`.
fn program(name: &str) -> Command {
    let mut program = Command::new(std::env::current_exe().unwrap());
    program.args(["--exact", name, "--ignored", "--nocapture"]).env_remove("AWS_LAMBDA_RUNTIME_API");
    program
}

fn printed(output: &Output) -> (String, String) {
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
    (text(&output.stdout), text(&output.stderr))
}

#[test]
fn work_has_the_stack_of_a_large_future() {
    assert_eq!(program::run(async { Box::pin(large(7)).await }), LARGE);
}

#[test]
#[ignore = "run by another test as a Lambda function"]
fn function() {
    let _ = program::answer(&program::log(), |ctx, event| async move {
        assert!(ctx.deadline().is_some());
        match event.as_slice() {
            b"1" => panic!("a detail of the event"),
            b"2" => Err(Failure::new("ControlStepFailure", "not_ready")),
            _ => Ok(Answer::Json(Box::pin(large(event[0])).await.to_string())),
        }
    });
}

#[tokio::test]
async fn each_invocation_runs_on_a_worker_and_fails_alone() {
    let (told, output) =
        lambda::testing::invoke(&mut program("function"), &["1", "2", "3"], Duration::from_secs(60)).await;
    let (_, errors) = printed(&output);
    let bodies: Vec<_> = told.iter().map(|request| std::str::from_utf8(request.body()).unwrap()).collect();
    let panicked = r#"{"errorType":"Panic","errorMessage":"the handler panicked"}"#;
    let failed = r#"{"errorType":"ControlStepFailure","errorMessage":"not_ready"}"#;
    assert_eq!(bodies, [panicked, failed, &LARGE.to_string()], "{errors}");
    assert!(errors.contains("panicked at ") && !errors.contains("a detail"), "{errors}");
    assert!(errors.contains("milo_function_stopped"), "{errors}");
}

#[test]
#[ignore = "run by another test as a program of its own"]
fn local() {
    for event in ["answered", "failed"] {
        let read = move || Ok(event.as_bytes().to_vec());
        let _ = program::answer_events(&program::log(), read, "The step failed", |ctx, event| async move {
            assert!(ctx.deadline().is_none());
            match event.as_slice() {
                b"failed" => Err(Failure::new("ControlStepFailure", "not_ready")),
                _ => Ok(r#"{"status":"dispatched"}"#.to_owned()),
            }
        });
    }
    let unread = || Err(std::io::Error::other("a detail"));
    let _ = program::answer_events(&program::log(), unread, "The step failed", |_, _| async { unreachable!() });
}

#[tokio::test]
async fn outside_lambda_one_event_is_run_and_its_answer_printed() {
    let (answered, failed) = printed(&program("local").output().await.unwrap());
    assert!(answered.contains("\n{\"status\":\"dispatched\"}\n"), "{answered}");
    assert_eq!(failed, "The step failed (not_ready).\nThe event could not be read.\n");
}
