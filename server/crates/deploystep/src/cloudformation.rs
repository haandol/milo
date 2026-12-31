//! How a step answers CloudFormation: the request is an invocation of the function, the answer a document that is put at
//! the address the request names. A stack waits up to an hour for an answer that does not come.

use std::panic::AssertUnwindSafe;
use std::time::Duration;

use bytes::Bytes;
use ctx::Ctx;
use futures::FutureExt;
use http::StatusCode;
use httpc::Client;
use jsjson::{Object, Value};
use logging::Log;

use crate::{Data, Failure, Properties, Step};

/// What is kept of the function's time to answer CloudFormation when a step takes the rest.
pub(crate) const ANSWER_TIME: Duration = Duration::from_secs(5);

/// Runs `step` for one request about its resource and answers CloudFormation, also when the step panics or its time runs
/// out. CloudFormation takes an answer whose physical id differs from the one it knows as a replacement, and deletes the
/// resource of the old id, so a known id is always kept.
///
/// The invocation fails when CloudFormation did not take the answer or the step panicked: Lambda then runs it again.
pub async fn handle(
    step: &dyn Step,
    client: &dyn Client,
    log: &Log,
    ctx: &Ctx,
    event: &[u8],
) -> Result<lambda::Answer, lambda::Failure> {
    let Some(event) = Event::read(event) else {
        log.error("milo_deploy_step_event_invalid", &[]);
        return Err(lambda::Failure::new("InvalidEvent", "the event is no request of CloudFormation"));
    };
    let id = match event.physical_id.as_str() {
        "" => step.id(&event.logical_id, &event.properties),
        known => known.to_owned(),
    };
    let ran = AssertUnwindSafe(run(step, ctx, &event)).catch_unwind().await;
    let panicked = ran.is_err();
    let outcome = match ran {
        Ok(outcome) => outcome.map_err(|failure| format!("{} failed: {failure}", step.title())),
        Err(_) => Err("Function panicked, see log stream for details".to_owned()),
    };
    if let Err(reason) = &outcome {
        log.error("milo_deploy_step_failed", &[("reason", reason)]);
    }
    if let Err(error) = send(client, &event.response_url, &answer(&event, id, outcome)).await {
        log.error("milo_deploy_step_unanswered", &[("reason", &error.to_string())]);
        return Err(lambda::Failure::new("Unanswered", "CloudFormation did not take the answer"));
    }
    if panicked {
        return Err(lambda::Failure::new("Panic", "the step panicked"));
    }
    // Nobody reads what the function itself answers.
    Ok(lambda::Answer::Json("null".to_owned()))
}

/// A request of CloudFormation about a step's resource. What it does not state is empty.
struct Event {
    is_deletion: bool,
    request_id: String,
    response_url: String,
    stack_id: String,
    logical_id: String,
    physical_id: String,
    properties: Properties,
}

impl Event {
    /// None when `text` is no JSON object: nothing in it can say where the answer goes.
    fn read(text: &[u8]) -> Option<Event> {
        let Ok(Value::Object(event)) = jsjson::parse_bytes(text) else { return None };
        let properties = event.object("ResourceProperties").into_iter().flat_map(Object::iter);
        Some(Event {
            is_deletion: event.text("RequestType") == "Delete",
            request_id: event.text("RequestId"),
            response_url: event.text("ResponseURL"),
            stack_id: event.text("StackId"),
            logical_id: event.text("LogicalResourceId"),
            physical_id: event.text("PhysicalResourceId"),
            properties: properties
                .map(|(name, value)| {
                    let text = value.as_js().map_or_else(|| value.to_json(), |text| text.lossy().into_owned());
                    (name.lossy(), text)
                })
                .collect(),
        })
    }
}

/// Deletion undoes the step, and any other request brings about what the properties describe.
async fn run(step: &dyn Step, ctx: &Ctx, event: &Event) -> Result<Data, Failure> {
    let end = ctx.deadline().and_then(|end| end.checked_sub(ANSWER_TIME));
    let ctx = &end.map_or_else(|| ctx.clone(), |end| ctx.with_deadline(end));
    if event.is_deletion {
        return step.remove(ctx, &event.properties).await.map(|()| Data::new());
    }
    step.ensure(ctx, &event.properties).await
}

fn answer(event: &Event, id: String, outcome: Result<Data, String>) -> Object {
    let answer = Object::new()
        .with("Status", if outcome.is_ok() { "SUCCESS" } else { "FAILED" })
        .with("RequestId", event.request_id.as_str())
        .with("LogicalResourceId", event.logical_id.as_str())
        .with("StackId", event.stack_id.as_str())
        .with("PhysicalResourceId", id);
    match outcome {
        Err(reason) => answer.with("Reason", reason),
        Ok(data) if data.is_empty() => answer,
        Ok(data) => {
            let data = data.into_iter().fold(Object::new(), |data, (name, value)| data.with(name, value));
            answer.with("Data", data)
        }
    }
}

/// Puts the answer at its address. The address is signed for a request that states no content type.
async fn send(client: &dyn Client, url: &str, answer: &Object) -> base::Result<()> {
    let target = httpc::target(&uri::parse(url)?)?;
    let request = http::Request::put(target).body(Bytes::from(answer.to_json()))?;
    let status = client.send(request).await?.status();
    if status != StatusCode::OK {
        base::bail!("status {}", status.as_u16());
    }
    Ok(())
}
