//! The conductors as executions of a Step Functions state machine.

use std::collections::HashSet;
use std::time::Duration;

use awsconf::{ProvideErrorMetadata, SdkConfig};
use ctx::DeadlineExceeded;
use jsjson::{Object, Value, arr, obj};
use ports::ConductorPort;
use runtime_client::StepFunctionsConductors;

use crate::controls::answer;
use crate::fixture::{background, locked};
use crate::services::{called, refusal, service, silent};

const MACHINE: &str = "arn:aws:states:ap-northeast-1:123456789012:stateMachine:milo-conductor";

fn conductors(config: &SdkConfig) -> StepFunctionsConductors {
    StepFunctionsConductors::new(config, MACHINE)
}

#[tokio::test]
async fn a_conductor_is_the_execution_named_by_its_identity_with_only_its_run_as_input() {
    let (config, requests) = service(|_| Ok(answer(200, &[], r#"{"executionArn":"arn","startDate":1.5}"#)));
    conductors(&config).start(&background(), "run-1", "conductor-1").await.unwrap();
    let requests = locked(&requests);
    let [request] = &requests[..] else { panic!("{requests:?}") };
    let started = obj! {
        "stateMachineArn" => MACHINE,
        "name" => "conductor-1",
        "input" => r#"{"runId":"run-1","conductor":"conductor-1","loop":0}"#,
    };
    assert_eq!(called(request), ("StartExecution", started.into()));
}

#[tokio::test]
async fn starting_a_conductor_again_is_done_and_any_other_failure_is_passed_on() {
    let (existing, _) = service(|_| Ok(refusal(400, "ExecutionAlreadyExists")));
    conductors(&existing).start(&background(), "run-1", "conductor-1").await.unwrap();
    // A machine that is not there, and an execution that cannot be told apart from another one of the name.
    for kind in ["StateMachineDoesNotExist", "InvalidName"] {
        let (failing, _) = service(move |_| Ok(refusal(400, kind)));
        let failure = conductors(&failing).start(&background(), "run-1", "conductor-1").await.unwrap_err();
        assert_eq!(code_of(&failure), Some(kind));
        assert!(!failure.to_string().contains("secret provider detail"), "{failure}");
    }
}

/// A running execution as the service lists it.
fn running(name: &str) -> Object {
    obj! {
        "executionArn" => format!("{MACHINE}:{name}"),
        "stateMachineArn" => MACHINE,
        "name" => name,
        "status" => "RUNNING",
        "startDate" => 1,
    }
}

/// The code of the refused start.
fn code_of(failure: &base::Error) -> Option<&str> {
    type Refused = aws_sdk_sfn::error::SdkError<aws_sdk_sfn::operation::start_execution::StartExecutionError>;
    failure.find::<Refused>().and_then(ProvideErrorMetadata::code)
}

#[tokio::test]
async fn the_running_conductors_are_read_page_by_page() {
    let (config, requests) = service(|request| {
        let page = match called(request).1.member("nextToken").as_js() {
            Some(token) => token.lossy().parse::<i32>().unwrap(),
            None => 0,
        };
        // An execution without a name is no conductor.
        let mut listed = obj! { "executions" => arr![running(&format!("conductor-{page}")), running("")] };
        if page < 2 {
            listed.set("nextToken", (page + 1).to_string());
        }
        Ok(answer(200, &[], listed.to_json()))
    });
    let live = conductors(&config).live(&background()).await.unwrap().unwrap();
    assert_eq!(live, HashSet::from(["conductor-0", "conductor-1", "conductor-2"].map(str::to_owned)));
    let asked: Vec<Value> = locked(&requests).iter().map(|request| called(request).1).collect();
    let page = obj! { "stateMachineArn" => MACHINE, "statusFilter" => "RUNNING", "maxResults" => 1000 };
    let next = |token: &str| {
        let mut page = page.clone();
        page.set("nextToken", token);
        Value::from(page)
    };
    assert_eq!(asked, [page.clone().into(), next("1"), next("2")]);
}

#[tokio::test]
async fn conductors_on_more_pages_than_one_pass_reads_are_unknown() {
    let endless = obj! { "executions" => arr![running("conductor")], "nextToken" => "more" }.to_json();
    let (config, requests) = service(move |_| Ok(answer(200, &[], endless.clone())));
    assert_eq!(conductors(&config).live(&background()).await.unwrap(), None);
    assert_eq!(locked(&requests).len(), 20);
    let (failing, _) = service(|_| Ok(refusal(400, "StateMachineDoesNotExist")));
    assert!(conductors(&failing).live(&background()).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn every_call_is_bounded_in_time() {
    let conductors = conductors(&silent());
    let begun = tokio::time::Instant::now();
    let unanswered = conductors.start(&background(), "run-1", "conductor-1").await.unwrap_err();
    assert!(unanswered.is(&DeadlineExceeded), "{unanswered:?}");
    assert_eq!(begun.elapsed(), Duration::from_secs(10));
    let unanswered = conductors.live(&background()).await.unwrap_err();
    assert!(unanswered.is(&DeadlineExceeded), "{unanswered:?}");
    assert_eq!(begun.elapsed(), Duration::from_secs(20));
}
