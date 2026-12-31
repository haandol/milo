use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_types::error::ErrorMetadata;
use bytes::Bytes;
use ctx::Ctx;
use http::{Method, Request, Response};
use httpc::Body;
use logging::Log;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::aws_double::{Answer, Service, config};
use crate::{Data, Failure, Properties, Step, handle};

/// What came of one request: what CloudFormation received, how the invocation ended and what was logged.
pub(crate) struct Handled {
    pub(crate) answer: Value,
    pub(crate) invocation: Result<(), lambda::Failure>,
    pub(crate) log: String,
}

/// Lines of a log.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs a step for an event as Lambda does. CloudFormation answers with `status`.
async fn handled_with(status: u16, step: &dyn Step, ctx: &Ctx, event: Value) -> Handled {
    let mut event = event;
    event["ResponseURL"] = json!("https://answers.example/stack?X-Amz-Signature=a%2Fb");
    event["StackId"] = json!("stack");
    event["RequestId"] = json!("request");
    event["LogicalResourceId"] = json!("Step");
    let received = Arc::new(Mutex::new(Vec::new()));
    let receiver = received.clone();
    let client = move |request: Request<Bytes>| {
        receiver.lock().unwrap().push(request);
        std::future::ready(Ok(Response::builder().status(status).body(Body::empty()).unwrap()))
    };
    let lines = Lines::default();
    let log = Log::new(lines.clone(), |_| None);
    let invocation = handle(step, &client, &log, ctx, event.to_string().as_bytes()).await.map(|_| ());
    let received = std::mem::take(&mut *received.lock().unwrap());
    let [request] = received.as_slice() else { panic!("{} answers", received.len()) };
    assert_eq!(request.method(), Method::PUT);
    assert_eq!(request.uri(), "https://answers.example/stack?X-Amz-Signature=a%2Fb");
    assert!(!request.headers().contains_key("content-type"), "the address takes no content type");
    let answer: Value = serde_json::from_slice(request.body()).unwrap();
    assert_eq!(
        (&answer["StackId"], &answer["RequestId"], &answer["LogicalResourceId"]),
        (&json!("stack"), &json!("request"), &json!("Step"))
    );
    let log = String::from_utf8(std::mem::take(&mut lines.0.lock().unwrap())).unwrap();
    Handled { answer, invocation, log }
}

pub(crate) async fn handled(step: &dyn Step, event: Value) -> Handled {
    handled_with(200, step, &Ctx::background(), event).await
}

/// A step that ensures what the function does.
struct Fixed<F>(F);

#[async_trait]
impl<F: Fn() -> Result<Data, Failure> + Send + Sync> Step for Fixed<F> {
    fn title(&self) -> &'static str {
        "Test step"
    }

    fn id(&self, _: &str, properties: &Properties) -> String {
        format!("test-{}", properties.text("name"))
    }

    async fn ensure(&self, _: &Ctx, _: &Properties) -> Result<Data, Failure> {
        (self.0)()
    }
}

#[tokio::test]
async fn a_step_answers_its_data_under_a_stable_id() {
    let step = Fixed(|| Ok(Data::from([("Sub", "s".to_owned())])));
    let created = handled(&step, json!({ "RequestType": "Create", "ResourceProperties": { "name": "a" } })).await;
    assert_eq!(created.invocation, Ok(()));
    assert_eq!(created.answer["Status"], "SUCCESS");
    assert_eq!(created.answer["Data"], json!({ "Sub": "s" }));
    assert_eq!(created.answer["PhysicalResourceId"], "test-a");
    assert_eq!(created.answer.get("Reason"), None);
    // Another name must not look like a replacement, which CloudFormation would follow with a deletion.
    let known = json!({
        "RequestType": "Update", "PhysicalResourceId": "test-a", "ResourceProperties": { "name": "b" }
    });
    assert_eq!(handled(&step, known.clone()).await.answer["PhysicalResourceId"], "test-a");
    let failing: [&dyn Step; 2] = [&Fixed(|| Err(Failure::named("Error"))), &Fixed(|| panic!("a detail"))];
    for step in failing {
        let failed = handled(step, known.clone()).await;
        assert_eq!(failed.answer["Status"], "FAILED");
        assert_eq!(failed.answer["PhysicalResourceId"], "test-a");
    }
}

#[tokio::test]
async fn a_failure_leaves_as_its_name_only() {
    const PRIVATE: &str = "arn:aws:iam::123456789012:role/private";
    let refused = ErrorMetadata::builder().code("UserNotFoundException").message(PRIVATE).build();
    let no_answer = SdkError::<ErrorMetadata, ()>::timeout_error(PRIVATE);
    let failures = [
        ("UserNotFoundException", Failure::from(SdkError::service_error(refused, ()))),
        ("MissingSubject", Failure::named("MissingSubject")),
        ("Error", Failure::from(no_answer)),
        ("Error", Failure::from(base::err!("{PRIVATE}"))),
    ];
    for (name, failure) in failures {
        let failed = handled(&Fixed(|| Err(failure.clone())), json!({ "RequestType": "Create" })).await;
        // CloudFormation knows of the failure, so the invocation is none that Lambda should repeat.
        assert_eq!(failed.invocation, Ok(()));
        assert_eq!(failed.answer["Status"], "FAILED");
        assert_eq!(failed.answer["Reason"], format!("Test step failed: {name}"));
        assert_eq!(failed.answer.get("Data"), None);
        assert!(failed.log.contains(&format!("Test step failed: {name}")) && !failed.log.contains(PRIVATE));
    }
}

#[tokio::test]
async fn a_panic_is_answered_as_a_failure_without_its_message() {
    let step = Fixed(|| panic!("a detail"));
    let panicked = handled(&step, json!({ "RequestType": "Create", "ResourceProperties": { "name": "a" } })).await;
    assert_eq!(panicked.answer["Status"], "FAILED");
    assert_eq!(panicked.answer["Reason"], "Function panicked, see log stream for details");
    assert_eq!(panicked.answer["PhysicalResourceId"], "test-a");
    assert_eq!(panicked.invocation, Err(lambda::Failure::new("Panic", "the step panicked")));
    assert!(!panicked.log.contains("a detail"));
}

/// A step that waits for something that does not come.
struct Waiting;

#[async_trait]
impl Step for Waiting {
    fn title(&self) -> &'static str {
        "Test step"
    }

    fn id(&self, logical_id: &str, _: &Properties) -> String {
        logical_id.to_owned()
    }

    async fn ensure(&self, ctx: &Ctx, _: &Properties) -> Result<Data, Failure> {
        Ok(ctx.run(std::future::pending()).await?)
    }
}

#[tokio::test(start_paused = true)]
async fn a_step_that_does_not_end_is_answered_before_the_functions_time_is_over() {
    let end = Instant::now() + Duration::from_secs(120);
    let ctx = Ctx::background().with_deadline(end);
    let late = handled_with(200, &Waiting, &ctx, json!({ "RequestType": "Create" })).await;
    assert_eq!(late.answer["Reason"], "Test step failed: Error");
    assert_eq!(late.invocation, Ok(()));
    assert_eq!(end - Instant::now(), Duration::from_secs(5));
}

#[tokio::test]
async fn an_answer_that_is_not_taken_fails_the_invocation() {
    let step = Fixed(|| Ok(Data::new()));
    for status in [403, 500, 204] {
        let refused = handled_with(status, &step, &Ctx::background(), json!({ "RequestType": "Create" })).await;
        assert!(refused.invocation.is_err(), "{status}");
        assert!(refused.log.contains("milo_deploy_step_unanswered"), "{}", refused.log);
        assert!(!refused.log.contains("Signature"), "the address is a credential: {}", refused.log);
    }
}

#[tokio::test]
async fn an_event_that_is_no_request_runs_nothing() {
    let step = Fixed(|| panic!("the step ran"));
    let client = |_| std::future::ready(Err(httpc::Error::unsent(base::err!("nothing to answer"))));
    let log = Log::new(std::io::sink(), |_| None);
    for event in ["", "[]", "\"Create\""] {
        let ended = handle(&step, &client, &log, &Ctx::background(), event.as_bytes()).await;
        assert_eq!(ended.map(|_| ()).map_err(|_| ()), Err(()), "{event}");
    }
}

/// Answers its properties.
struct Echo;

#[async_trait]
impl Step for Echo {
    fn title(&self) -> &'static str {
        "Test step"
    }

    fn id(&self, logical_id: &str, _: &Properties) -> String {
        logical_id.to_owned()
    }

    async fn ensure(&self, _: &Ctx, properties: &Properties) -> Result<Data, Failure> {
        Ok(["Text", "Number", "Switch", "Absent"].map(|name| (name, properties.text(name).to_owned())).into())
    }
}

#[tokio::test]
async fn a_property_is_read_as_text() {
    let properties = json!({ "Text": "한글 \"a\"", "Number": 30, "Switch": true });
    let echoed = handled(&Echo, json!({ "RequestType": "Create", "ResourceProperties": properties })).await;
    let expected = json!({ "Text": "한글 \"a\"", "Number": "30", "Switch": "true", "Absent": "" });
    assert_eq!(echoed.answer["Data"], expected);
}

/// The calls of an account that agrees to everything.
#[derive(Default)]
struct Calls(Vec<String>);

impl Service for Calls {
    fn call(&mut self, operation: &str, _: &Value) -> Answer {
        self.0.push(operation.to_owned());
        Ok(json!({}))
    }
}

#[tokio::test]
async fn only_the_installation_agents_step_removes_anything() {
    let steps = ["runtime-logs", "operator-bootstrap", "installation-agent", "shared-observability"];
    for name in steps {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let step = crate::step(name, &config(&calls)).unwrap();
        let deletion = json!({ "RequestType": "Delete", "PhysicalResourceId": "known" });
        let deleted = handled(&*step, deletion).await;
        assert_eq!(deleted.answer["Status"], "SUCCESS", "{name}");
        assert_eq!(deleted.answer["PhysicalResourceId"], "known", "{name}");
        assert_eq!(deleted.answer.get("Data"), None, "{name}");
        let expected: &[&str] = if name == "installation-agent" { &["AdminDeleteUser"] } else { &[] };
        assert_eq!(calls.lock().unwrap().0, expected, "{name}");
    }
    assert!(crate::step("another", &config(&Arc::new(Mutex::new(Calls::default())))).is_none());
}

#[tokio::test]
async fn a_resource_without_a_name_is_named_after_what_its_step_is_for() {
    let properties = json!({ "email": "operator@example.com", "username": "agent@milo.invalid" });
    let names = [
        ("runtime-logs", "runtime-logs-Step", "runtime-logs-Step"),
        ("operator-bootstrap", "operator-operator@example.com", "operator-none"),
        ("installation-agent", "installation-agent-agent@milo.invalid", "installation-agent-none"),
        ("shared-observability", "shared-observability-Step", "shared-observability-Step"),
    ];
    for (name, given, without) in names {
        for (properties, expected) in [(&properties, given), (&json!({}), without)] {
            let step = crate::step(name, &config(&Arc::new(Mutex::new(Calls::default())))).unwrap();
            let created =
                handled(&*step, json!({ "RequestType": "Delete", "ResourceProperties": properties })).await;
            assert_eq!(created.answer["PhysicalResourceId"], expected);
        }
    }
}
