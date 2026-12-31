//! The local Responses provider behind the model gateway. It tells each model process by the job its instructions name: the
//! first request of a command job is answered with a call of the real command tool, every other one with the job's final
//! answer. A request that breaks an expectation gets no answer and its connection is closed, so the model process fails.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use base::Result;
use bytes::Bytes;
use http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE};
use http::{HeaderValue, Request, Response};
use httpc::testing::Server;
use httpc::{Body, Error};
use jsjson::{Object, Value};
use rt_sandbox::shell_word;

use crate::answer::{Answer, command_tool, final_answer};
use crate::expectation::{ensure, expected};
use crate::fixture::sha256_hex;
use crate::scripts::{
    PROBES_WRITTEN, REVIEW_WAS_READ_ONLY, UI_PASSWORD, UI_USERNAME, probe_writer, ui_probe_writer,
};

/// The bearer key the gateway authenticates its requests with.
pub const KEY: &str = "native-fixture-key";

const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

/// What opens the instructions of a probe writer.
pub const PROBE_WRITER: &str = "Write the evaluation probes of the adopted plan";

/// What opens a probe writer's instruction to write UI tests too, which only an evaluation with the UI test lane has.
pub const UI_LANE: &str = "Also write UI tests: the trusted runner later drives them in a browser";

/// The work of one kind of model process. The planner, the probe writer and the judge are processes of their own; a probe
/// writer that is told about the UI test lane is a job of its own, so that its calls are counted apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Job {
    Plan,
    UiProbes,
    Probes,
    Judge,
    Business,
    Cancel,
    Workflow,
    Review,
    Ontology,
    /// An ontology whose candidate contradicts its model.
    UnsoundOntology,
    Complete,
}

impl Job {
    /// The job whose words are in what a model process sent.
    pub fn of(input: &str) -> Job {
        let jobs: [(&[&str], Job); 10] = [
            (&["Plan phase of a change run"], Job::Plan),
            (&[PROBE_WRITER, UI_LANE], Job::UiProbes),
            (&[PROBE_WRITER], Job::Probes),
            (&["Choose what follows this evaluation"], Job::Judge),
            (&["native-business"], Job::Business),
            (&["native-cancel"], Job::Cancel),
            (&["native-workflow"], Job::Workflow),
            (&["native-review"], Job::Review),
            (&["native-ontology"], Job::Ontology),
            (&["native-unsound-ontology"], Job::UnsoundOntology),
        ];
        let named = jobs.into_iter().find(|(words, _)| words.iter().all(|words| input.contains(words)));
        named.map_or(Job::Complete, |(_, job)| job)
    }

    pub fn name(self) -> &'static str {
        match self {
            Job::Plan => "plan",
            Job::UiProbes => "uiprobes",
            Job::Probes => "probes",
            Job::Judge => "judge",
            Job::Business => "business",
            Job::Cancel => "cancel",
            Job::Workflow => "workflow",
            Job::Review => "review",
            Job::Ontology => "ontology",
            Job::UnsoundOntology => "unsoundontology",
            Job::Complete => "complete",
        }
    }

    /// The reasoning effort its requests ask for: medium to write probes, to review finished work and to prepare an
    /// ontology, high to plan, build and judge.
    pub fn effort(self) -> &'static str {
        match self {
            Job::UiProbes | Job::Probes | Job::Review | Job::Ontology | Job::UnsoundOntology => "medium",
            _ => "high",
        }
    }

    /// Whether it belongs to the evaluator, which knows only the plan.
    fn is_evaluator(self) -> bool {
        matches!(self, Job::UiProbes | Job::Probes | Job::Judge)
    }

    /// The command it runs before it answers; None when it only answers.
    fn command(self, bun: &str) -> Option<String> {
        let bun = shell_word(bun);
        match self {
            Job::Plan | Job::Judge | Job::Ontology | Job::UnsoundOntology => None,
            Job::UiProbes => Some(format!("{bun} -e {}", shell_word(&ui_probe_writer()))),
            Job::Probes => Some(format!("{bun} -e {}", shell_word(&probe_writer()))),
            Job::Cancel => Some(format!("{bun} cancel.mjs")),
            Job::Review => Some(format!("{bun} review.mjs")),
            Job::Business | Job::Workflow | Job::Complete => Some(format!("{bun} command.mjs")),
        }
    }

    /// What a later request must have in it: what the job's command printed.
    fn printed(self) -> Option<(&'static str, &'static str)> {
        match self {
            Job::UiProbes | Job::Probes => Some((PROBES_WRITTEN, "probe writer lacks its command output")),
            Job::Review => Some((REVIEW_WAS_READ_ONLY, "review lacks its command output")),
            _ => None,
        }
    }
}

pub struct Provider {
    server: Server,
    desk: Arc<Desk>,
}

impl Provider {
    /// Listens on a free loopback port until it is dropped. `bun` is the Bun of the isolation, which runs the commands the
    /// provider calls.
    pub async fn start(bun: &str) -> Provider {
        let desk = Arc::new(Desk { bun: bun.to_owned(), asked: Mutex::default() });
        let answering = desk.clone();
        let server = Server::start(move |request: Request<Bytes>| {
            let answered = answering.answer(&request).map(|events| {
                let mut answer = Response::new(Body::from(events));
                answer.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
                answer.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
                answer
            });
            std::future::ready(answered.map_err(Error::unanswered))
        })
        .await;
        Provider { server, desk }
    }

    /// `http://127.0.0.1:port`, without a path.
    pub fn url(&self) -> &str {
        self.server.url()
    }

    /// How many requests of the job it admitted.
    pub fn asked(&self, job: Job) -> usize {
        self.desk.asked().jobs.get(&job).copied().unwrap_or(0)
    }

    /// How many times it called the command tool.
    pub fn tool_calls(&self) -> usize {
        self.desk.asked().tool_calls
    }

    /// How many requests had the provider's key.
    pub fn authorized(&self) -> usize {
        self.desk.asked().authorized
    }
}

/// What answers the requests, and what it was asked.
struct Desk {
    bun: String,
    asked: Mutex<Asked>,
}

#[derive(Default)]
struct Asked {
    jobs: BTreeMap<Job, usize>,
    tool_calls: usize,
    authorized: usize,
}

impl Desk {
    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The event stream that answers the request.
    fn answer(&self, request: &Request<Bytes>) -> Result<String> {
        ensure(request.uri() == "/v1/responses", "unexpected path")?;
        let authorization = request.headers().get(AUTHORIZATION);
        ensure(authorization.is_some_and(|key| *key == format!("Bearer {KEY}")), "unexpected authorization")?;
        ensure(request.body().len() <= MAX_REQUEST_BYTES, "a request over the size limit")?;
        let mut asked = self.asked();
        asked.authorized += 1;
        let request: Object = jsjson::decode(request.body())?;
        let input = expected(request.get("input"), "request without input")?.to_json();
        let job = Job::of(&input);
        let effort = request.member("reasoning").member("effort").as_js();
        ensure(
            effort.is_some_and(|effort| *effort == job.effort()),
            "Each stage must ask for its own reasoning effort.",
        )?;
        if job.is_evaluator() {
            keeps_evaluator_apart(&input)?;
        }
        let requests = asked.jobs.entry(job).or_default();
        *requests += 1;
        let requests = *requests;
        if let Some((output, expectation)) = job.printed() {
            ensure(requests == 1 || input.contains(output), expectation)?;
        }
        offers_only_its_tools(&request)?;
        let tool = command_tool(request.member("tools"))?;
        let answer = Answer { job, number: requests };
        if requests == 1
            && let Some(command) = job.command(&self.bun)
        {
            let tool = expected(tool, "Pinned CLI must advertise a real command tool.")?;
            asked.tool_calls += 1;
            return Ok(answer.calls(&tool, &command));
        }
        let is_checking = input.contains("Inspect the delivered change and fixed request for this step.");
        Ok(answer.says(&final_answer(job, is_checking, &self.bun).to_json()))
    }
}

/// The evaluator never receives repository input, and learns the test accounts by name alone: their values reach only the
/// trusted runner.
fn keeps_evaluator_apart(input: &str) -> Result<()> {
    let answer_digest = sha256_hex("before");
    let repository = ["native-business", "command.mjs", "check.mjs", "docs/adr", &answer_digest];
    let has = |hidden: &[&str]| hidden.iter().any(|hidden| input.contains(hidden));
    ensure(!has(&repository), "The evaluator must never receive repository input.")?;
    ensure(!has(&[UI_USERNAME, UI_PASSWORD]), "The evaluator must never receive an account value.")
}

/// Codex knows the model by its catalog entry: it offers the patch tool, and no other agent or tool search. Only a model
/// that is named by an inference profile, as the gate's is, has an entry.
fn offers_only_its_tools(request: &Object) -> Result<()> {
    let is_catalogued = request.string("model").is_some_and(|model| model.contains(".openai."));
    let offered = request.get("tools").map(Value::to_json).unwrap_or_default();
    ensure(!is_catalogued || offered.contains(r#""apply_patch""#), "Codex must offer the model its patch tool.")?;
    let others = [r#""collaboration""#, r#""tool_search""#];
    ensure(!others.iter().any(|other| offered.contains(other)), "Codex must offer only the runtime's tools.")
}
