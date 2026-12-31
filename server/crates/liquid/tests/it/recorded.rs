//! `testdata/profile-domain.json`, the recorded behaviour of the engine: bodies with their problem and what they
//! render to under each input, the `issue` of requests, and the work instructions of runs.

use std::sync::LazyLock;

use cstore::{Run, RunKind, RunStatus, TicketSnapshot, WorkRequestSource};
use jsjson::{Object, Value};
use liquid::{
    TemplateBlocker, TemplateError, TemplateInput, TemplateIssue, TemplateRequest, render_work_template,
    template_problem, work_instructions,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::support::NOW;

#[derive(Deserialize)]
struct Recorded {
    now: i64,
    inputs: Vec<Input>,
    templates: Vec<Template>,
    issues: Vec<IssueCase>,
    instructions: Vec<InstructionsCase>,
}

#[derive(Deserialize)]
struct Input {
    issue: Issue,
    attempt: Option<f64>,
}

#[derive(Deserialize)]
struct Issue {
    id: String,
    identifier: String,
    title: String,
    description: String,
    priority: Option<f64>,
    state: Option<String>,
    branch_name: Option<String>,
    url: Option<String>,
    labels: Vec<String>,
    blocked_by: Vec<Blocker>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

#[derive(Deserialize)]
struct Blocker {
    id: Option<String>,
    identifier: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct Template {
    body: Option<String>,
    /// A text and how many of it are the body, for a long one.
    repeat: Option<(String, usize)>,
    problem: Option<String>,
    /// What the body renders to under each input: the text, its digest when it is long, or the error.
    outcomes: Vec<String>,
}

#[derive(Deserialize)]
struct IssueCase {
    request: Request,
    issue: Issue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    id: String,
    title: String,
    body: String,
    source: WorkRequestSource,
    created_at: f64,
    updated_at: f64,
    ticket: Option<TicketSnapshot>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstructionsCase {
    /// The fields of the run the instructions read.
    run: Object,
    request: Option<Request>,
    earlier_rounds: f64,
    result: String,
}

impl From<&Issue> for TemplateIssue {
    fn from(issue: &Issue) -> TemplateIssue {
        let blocked_by = issue.blocked_by.iter().map(|blocker| TemplateBlocker {
            id: blocker.id.clone(),
            identifier: blocker.identifier.clone(),
            state: blocker.state.clone(),
        });
        TemplateIssue {
            id: issue.id.clone(),
            identifier: issue.identifier.clone(),
            title: issue.title.clone(),
            description: issue.description.clone(),
            priority: issue.priority,
            state: issue.state.clone(),
            branch_name: issue.branch_name.clone(),
            url: issue.url.clone(),
            labels: issue.labels.clone(),
            blocked_by: blocked_by.collect(),
            created_at: issue.created_at.clone(),
            updated_at: issue.updated_at.clone(),
        }
    }
}

impl From<&Request> for TemplateRequest {
    fn from(request: &Request) -> TemplateRequest {
        TemplateRequest {
            id: request.id.clone(),
            title: request.title.clone(),
            body: request.body.clone(),
            source: request.source.clone(),
            created_at: request.created_at,
            updated_at: request.updated_at,
            ticket: request.ticket.clone(),
        }
    }
}

static RECORDED: LazyLock<Recorded> =
    LazyLock::new(|| jsjson::decode(include_bytes!("../../testdata/profile-domain.json")).unwrap());

fn error_text(error: TemplateError) -> String {
    match error {
        TemplateError::Parse => "TemplateError:parse".into(),
        TemplateError::Render => "TemplateError:render".into(),
    }
}

/// An outcome as it is recorded: a text of more than 2,000 code units by its digest.
fn recorded(outcome: Result<String, TemplateError>) -> String {
    match outcome {
        Ok(text) if text.encode_utf16().count() > 2000 => format!("sha256:{:x}", Sha256::digest(&text)),
        Ok(text) => text,
        Err(error) => error_text(error),
    }
}

#[test]
fn every_recorded_body_has_its_problem_and_renders_as_recorded() {
    assert_eq!(RECORDED.now, NOW);
    let inputs: Vec<TemplateInput> = RECORDED
        .inputs
        .iter()
        .map(|input| TemplateInput { issue: (&input.issue).into(), attempt: input.attempt })
        .collect();
    let mut differences = Vec::new();
    for (index, template) in RECORDED.templates.iter().enumerate() {
        let repeated = template.repeat.as_ref().map(|(text, count)| text.repeat(*count));
        let body = template.body.clone().or(repeated).unwrap();
        let shown: String = body.chars().take(120).collect();
        let problem = template_problem(&body);
        if problem != template.problem.as_deref() {
            differences.push(format!("{index} {shown:?}: {problem:?}, recorded {:?}", template.problem));
        }
        assert_eq!(template.outcomes.len(), inputs.len());
        for (input, expected) in template.outcomes.iter().enumerate() {
            let outcome = recorded(render_work_template(&body, &inputs[input], &|| NOW));
            if outcome != *expected {
                differences.push(format!("{index} {shown:?}, input {input}:\n {outcome:?}\n {expected:?}"));
            }
        }
    }
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

#[test]
fn every_recorded_request_has_its_issue() {
    for case in &RECORDED.issues {
        assert_eq!(TemplateIssue::of(&(&case.request).into()), Ok((&case.issue).into()));
    }
}

#[test]
fn every_recorded_run_has_its_work_instructions() {
    for (index, case) in RECORDED.instructions.iter().enumerate() {
        // The recorded runs hold only the fields that are read.
        let mut run = jsjson::to_value(&Run::new(RunKind::Change, RunStatus::Running)).unwrap();
        let Value::Object(fields) = &mut run else { panic!("a run is an object") };
        fields.extend(case.run.iter().map(|(key, value)| (key.to_owned(), value)));
        let run: Run = jsjson::from_value(run).unwrap();
        let request = case.request.as_ref().map(TemplateRequest::from);
        let instructions = work_instructions(&run, request, case.earlier_rounds, &|| NOW);
        let instructions = instructions.unwrap_or_else(|error| error_text(*error.find().unwrap()));
        assert_eq!(instructions, case.result, "case {index}");
    }
}
