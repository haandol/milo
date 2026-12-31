//! The model provider of a delivery flow.

#[cfg(test)]
#[path = "model_tests.rs"]
mod model_tests;

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Result, err, system_now};
use bytes::Bytes;
use ctx::Ctx;
use http::{Response, header};
use httpc::Body;
use jsjson::{Object, Raw, Value, arr, obj};
use rt_gateway::Backend;
use serde::Deserialize;

/// The job of a model process, which a sentence tells that only its own instructions hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Job {
    Plan,
    Probes,
    Judge,
    Assess,
    /// The work of one step of an explicit workflow.
    Step,
    /// The other work of a run.
    Work,
}

/// The sentence of each job, the most specific first; what has none of them is work of a run.
pub const SENTENCES: [(Job, &str); 5] = [
    (Job::Plan, "Plan phase of a change run"),
    (Job::Probes, "Write the evaluation probes of the adopted plan"),
    (Job::Judge, "Choose what follows this evaluation"),
    (Job::Assess, "Review the actual pull request diff read-only"),
    (Job::Step, "Perform only the supplied workflow step"),
];

impl Job {
    fn of(input: &str) -> Job {
        let found = SENTENCES.into_iter().find(|(_, sentence)| input.contains(sentence));
        found.map_or(Job::Work, |(job, _)| job)
    }

    fn name(self) -> &'static str {
        match self {
            Job::Plan => "plan",
            Job::Probes => "probes",
            Job::Judge => "judge",
            Job::Assess => "assess",
            Job::Step => "step",
            Job::Work => "work",
        }
    }
}

/// What the model does in one job: the command it runs first, if any, and then its final text, a JSON value.
#[derive(Clone, Debug, PartialEq)]
pub struct Scripted {
    pub command: Option<String>,
    pub last: Value,
}

/// The substitute of the model provider behind the runtime's gateway. It answers each model process by its job, with what
/// the runner expected of the work it started last. The runtime, its isolation, the pinned Codex and every command and
/// check around it are the real ones.
#[derive(Default)]
pub struct Script(Mutex<Expected>);

#[derive(Default)]
struct Expected {
    answers: HashMap<Job, Scripted>,
    /// How many requests were answered.
    answered: u64,
}

#[derive(Deserialize)]
struct Request {
    input: Raw,
    #[serde(default)]
    tools: Vec<Object>,
}

impl Script {
    fn expected(&self) -> MutexGuard<'_, Expected> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets what these jobs answer from now on.
    pub fn expect(&self, answers: impl IntoIterator<Item = (Job, Scripted)>) {
        self.expected().answers.extend(answers);
    }

    /// The events of the answer to one Responses request.
    fn answer(&self, request: &[u8]) -> Result<String> {
        let Request { input, tools } = jsjson::decode(request)?;
        let input = String::from_utf8_lossy(&input);
        let job = Job::of(&input);
        let (scripted, id) = {
            let mut expected = self.expected();
            expected.answered += 1;
            let id = format!("{}-{}", job.name(), expected.answered);
            (expected.answers.get(&job).cloned(), id)
        };
        let unexpected = || err!("the model of the flow was asked for a job it has no answer for: {}", job.name());
        let Scripted { command, last } = scripted.ok_or_else(unexpected)?;
        let has_run = input.contains(r#""function_call_output""#);
        let call = command.filter(|_| !has_run).and_then(|command| call(&tools, &command, &id));
        let output = call.unwrap_or_else(|| message(&last, &id));
        Ok(events(output, &id))
    }
}

/// The call of the shell tool that runs the command; None when the request has no such tool.
fn call(tools: &[Object], command: &str, id: &str) -> Option<Object> {
    let is_shell = |tool: &&Object| matches!(&*tool.text("name"), "exec_command" | "shell_command" | "shell");
    let tool = tools.iter().find(is_shell)?;
    let takes_command = !tool.member("parameters").member("properties").member("command").is_undefined();
    let arguments = if takes_command {
        obj! { "command" => command, "workdir" => "/workspace" }
    } else {
        obj! { "cmd" => command, "workdir" => "/workspace", "yield_time_ms" => 30_000 }
    };
    Some(obj! {
        "id" => format!("fc_{id}"), "type" => "function_call", "call_id" => format!("call_{id}"),
        "name" => tool.member("name"), "arguments" => arguments.to_json(), "status" => "completed",
    })
}

fn message(last: &Value, id: &str) -> Object {
    let text = obj! { "type" => "output_text", "text" => last.to_json(), "annotations" => arr![] };
    obj! {
        "id" => format!("msg_{id}"), "type" => "message", "role" => "assistant", "status" => "completed",
        "content" => arr![text],
    }
}

/// The event stream of a response with this one output.
fn events(output: Object, id: &str) -> String {
    let usage = obj! {
        "input_tokens" => 100, "output_tokens" => 10, "total_tokens" => 110,
        "input_tokens_details" => obj! { "cached_tokens" => 0 },
        "output_tokens_details" => obj! { "reasoning_tokens" => 0 },
    };
    let response = obj! {
        "id" => format!("resp_{id}"), "object" => "response", "created_at" => system_now() / 1000,
        "status" => "completed", "model" => "flow-substitute", "output" => arr![&output], "usage" => usage,
    };
    let begun = response.clone().with("status", "in_progress").with("output", arr![]);
    let item = |kind: &'static str| (kind, obj! { "type" => kind, "output_index" => 0, "item" => &output });
    let whole = |kind: &'static str, response: Object| (kind, obj! { "type" => kind, "response" => response });
    let events = [
        whole("response.created", begun),
        item("response.output_item.added"),
        item("response.output_item.done"),
        whole("response.completed", response),
    ];
    let event = |(number, (kind, event)): (usize, (&str, Object))| {
        format!("event: {kind}\ndata: {}\n\n", event.with("sequence_number", number as f64).to_json())
    };
    events.into_iter().enumerate().map(event).collect()
}

#[async_trait]
impl Backend for Script {
    async fn probe(&self, _: &Ctx) -> Result<()> {
        Ok(())
    }

    async fn respond(&self, _: &Ctx, request: Bytes) -> Result<Response<Body>> {
        let mut response = Response::new(Body::from(self.answer(&request)?));
        let content_type = header::HeaderValue::from_static("text/event-stream");
        response.headers_mut().insert(header::CONTENT_TYPE, content_type);
        Ok(response)
    }
}
