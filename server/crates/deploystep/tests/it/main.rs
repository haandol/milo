//! The executable as Lambda runs it: a process that asks the Runtime API of the test for its events.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::{Method, Request, Response};
use httpc::testing::Server;
use httpc::{Body, Error};
use serde_json::{Value, json};
use tokio::process::Command;

/// The function of the step `name`, with nothing of this process's environment.
fn function(name: &str, runtime_api: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_deploy-step"));
    command
        .env_clear()
        .env("MILO_DEPLOY_STEP", name)
        .env("AWS_LAMBDA_RUNTIME_API", runtime_api)
        .env("AWS_LAMBDA_FUNCTION_NAME", "a-function")
        .env("AWS_LAMBDA_FUNCTION_VERSION", "1")
        .env("AWS_LAMBDA_FUNCTION_MEMORY_SIZE", "128")
        .env("AWS_REGION", "ap-northeast-1");
    command
}

/// The requests a server got.
type Requests = Arc<Mutex<Vec<Request<Bytes>>>>;

#[tokio::test]
async fn cloudformation_gets_the_outcome_of_the_step_the_function_is_for() {
    let answers = Requests::default();
    let receiver = answers.clone();
    let cloudformation = Server::start(move |request| {
        receiver.lock().unwrap().push(request);
        std::future::ready(Ok(Response::new(Body::empty())))
    })
    .await;
    // The step refuses these properties before it calls AWS.
    let event = json!({
        "RequestType": "Create",
        "RequestId": "request",
        "ResponseURL": format!("{}/stack?X-Amz-Signature=a%2Fb", cloudformation.url()),
        "StackId": "stack",
        "LogicalResourceId": "Logs",
        "ResourceType": "Custom::MiloLogs",
        "ResourceProperties": { "prefix": "/aws/lambda/", "retentionInDays": "30" },
    });
    let told = Requests::default();
    let teller = told.clone();
    let events = Mutex::new(vec![event.to_string()]);
    let runtime_api = Server::start(move |request: Request<Bytes>| {
        let answer = if request.method() == Method::GET {
            #[expect(clippy::disallowed_methods, reason = "the invocation's end")]
            let deadline = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_secs(60);
            events.lock().unwrap().pop().map(|event| {
                Response::builder()
                    .header("lambda-runtime-aws-request-id", "id")
                    .header("lambda-runtime-deadline-ms", deadline.as_millis().to_string())
                    .body(Body::from(event))
                    .unwrap()
            })
        } else {
            teller.lock().unwrap().push(request);
            Some(Response::builder().status(202).body(Body::empty()).unwrap())
        };
        std::future::ready(answer.ok_or_else(|| Error::unanswered(base::err!("no event is left"))))
    })
    .await;
    let address = runtime_api.url().strip_prefix("http://").unwrap();
    let ended = function("runtime-logs", address).output().await.unwrap();

    let answers = std::mem::take(&mut *answers.lock().unwrap());
    let log = String::from_utf8(ended.stderr).unwrap();
    let [answer] = answers.as_slice() else { panic!("{} answers\n{log}", answers.len()) };
    assert_eq!(answer.method(), Method::PUT);
    assert_eq!(answer.uri(), "/stack?X-Amz-Signature=a%2Fb");
    assert!(!answer.headers().contains_key("content-type"), "{:?}", answer.headers());
    let expected = json!({
        "Status": "FAILED",
        "RequestId": "request",
        "LogicalResourceId": "Logs",
        "StackId": "stack",
        "PhysicalResourceId": "runtime-logs-Logs",
        "Reason": "Code Runtime log retention failed: NotCodeRuntimeLogGroup",
    });
    assert_eq!(serde_json::from_slice::<Value>(answer.body()).unwrap(), expected);
    let told = told.lock().unwrap();
    let told: Vec<&str> = told.iter().map(|request| request.uri().path()).collect();
    assert_eq!(told, ["/2018-06-01/runtime/invocation/id/response"]);
    let line: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(line["msg"], "milo_deploy_step_failed");
    assert_eq!(line["reason"], "Code Runtime log retention failed: NotCodeRuntimeLogGroup");
}

#[tokio::test]
async fn a_function_of_no_known_step_does_not_start() {
    for name in ["", "another"] {
        let ended = function(name, "127.0.0.1:1").output().await.unwrap();
        assert_eq!(ended.status.code(), Some(1));
        let line: Value = serde_json::from_slice(&ended.stderr).unwrap();
        assert_eq!((&line["msg"], &line["step"]), (&json!("milo_deploy_step_unknown"), &json!(name)));
    }
}
