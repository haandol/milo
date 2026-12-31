//! What a model answers in and how the runner reads it. An answer is validated against the full contract here, whatever
//! schema the model was given. One outside it is an error without a runtime error code: the step that met it decides
//! what follows.

use base::{Error, Result};
use cruntime::{Candidate, EvaluationProbesOutput, EvaluationVerdict, PlanOutput, PullReview, WorkflowStep};
use domain::Stage;
use jsjson::{Object, Value, obj};
use rt_evidence::workflowartifacts::is_public;
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};

/// The schema of the named model answer. The schemas are built into the contract, so a missing one is a build defect.
pub(crate) fn schema(name: &str) -> Value {
    cruntime::answer_schema(name).expect("the contract holds every model answer schema")
}

/// The answer schema of a candidate of the stage.
pub(crate) fn candidate_schema(stage: Stage) -> Value {
    schema(&format!("candidate-{}", stage.as_str()))
}

/// The answer schema of a workflow step of the stage: the stage's candidate or none, and the step's public artifacts, null
/// for a step without one. It leaves no other artifact to report, because one refuses the whole answer, with all that was
/// spent on it. A list without items is no alternative: Bedrock answers nothing at all to a schema with `maxItems` 0.
pub(crate) fn step_schema(stage: Stage, step: &WorkflowStep) -> Value {
    let mut schema = schema(&format!("workflowStep-{}", stage.as_str()));
    let public: Vec<Value> = step.outputs.iter().filter(|id| is_public(step, id)).map(Value::from).collect();
    let properties = schema.as_object_mut().and_then(|schema| schema.object_mut("properties"));
    let properties = properties.expect("a step's answer has properties");
    if public.is_empty() {
        properties.set("artifacts", obj! { "type" => "null" });
    } else {
        let item = properties.object_mut("artifacts").and_then(|artifacts| artifacts.object_mut("items"));
        let item = item.and_then(|item| item.object_mut("properties"));
        item.expect("an artifact has an id").set("id", obj! { "type" => "string", "enum" => public });
    }
    schema
}

fn malformed() -> Error {
    Error::msg("the answer does not match its schema")
}

/// The JSON value a model's final answer starts with. Prose after it is ignored, so an answer that is right is not lost
/// to it; a second value is not, as it leaves open which one the answer is.
pub(crate) fn parse(text: &str) -> Result<Value> {
    let mut values = serde_json::Deserializer::from_str(text).into_iter::<IgnoredAny>();
    values.next().ok_or_else(malformed)?.map_err(|_| malformed())?;
    let (answer, rest) = text.split_at(values.byte_offset());
    if starts_with_value(rest.trim_start_matches([' ', '\t', '\r', '\n'])) {
        return Err(malformed());
    }
    jsjson::parse(answer).map_err(|_| malformed())
}

/// Whether the text starts with a scalar, or with what opens an array or object.
fn starts_with_value(text: &str) -> bool {
    let scalar = || serde_json::Deserializer::from_str(text).into_iter::<IgnoredAny>().next();
    text.starts_with(['{', '[']) || matches!(scalar(), Some(Ok(_)))
}

/// Reads the value as the named contract document.
fn decode<T: DeserializeOwned>(name: &str, value: Value) -> Result<T> {
    cruntime::check(name, &value).map_err(|_| malformed())?;
    jsjson::from_value(value).map_err(|_| malformed())
}

/// Reads a candidate of any stage as the contract defines it, with its defaults filled.
pub(crate) fn read_candidate(value: Value) -> Result<Candidate> {
    let mut candidate: Candidate = decode("candidate", value)?;
    for change in candidate.changes.iter_mut().flatten() {
        change.executable.get_or_insert(false);
    }
    Ok(candidate)
}

/// Reads a candidate of the stage.
pub(crate) fn read_candidate_of(stage: Stage, value: Value) -> Result<Candidate> {
    let candidate = read_candidate(value)?;
    if candidate.kind == stage { Ok(candidate) } else { Err(malformed()) }
}

/// A public artifact a workflow step reports.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct StepArtifact {
    pub id: String,
    pub summary: String,
}

/// A workflow step's answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct StepAnswer {
    pub candidate: Option<Candidate>,
    pub artifacts: Vec<StepArtifact>,
}

impl StepAnswer {
    pub fn artifact_ids(&self) -> Vec<String> {
        self.artifacts.iter().map(|artifact| artifact.id.clone()).collect()
    }
}

/// Reads a workflow step's answer: exactly a candidate of the stage or null, and the public artifacts, each an identity
/// and a summary, or null for none.
pub(crate) fn read_step_answer(stage: Stage, value: &Value) -> Result<StepAnswer> {
    let answer = exactly(value, ["candidate", "artifacts"])?;
    let (candidate, artifacts) = (answer.member("candidate"), answer.member("artifacts"));
    let artifacts = if artifacts.is_null() { &[] } else { artifacts.as_array().ok_or_else(malformed)? };
    Ok(StepAnswer {
        candidate: if candidate.is_null() { None } else { Some(read_candidate_of(stage, candidate.clone())?) },
        artifacts: artifacts.iter().map(read_step_artifact).collect::<Result<_>>()?,
    })
}

fn read_step_artifact(value: &Value) -> Result<StepArtifact> {
    let artifact = exactly(value, ["id", "summary"])?;
    Ok(StepArtifact {
        id: decode("id", artifact.member("id").clone())?,
        summary: decode("text", artifact.member("summary").clone())?,
    })
}

/// The object with exactly these members.
fn exactly<'v>(value: &'v Value, members: [&str; 2]) -> Result<&'v Object> {
    value
        .as_object()
        .filter(|object| object.len() == members.len() && members.iter().all(|member| object.has(member)))
        .ok_or_else(malformed)
}

/// Trims the object's text member as JavaScript does.
fn trim(object: Option<&mut Object>, member: &str) {
    if let Some(object) = object
        && let Some(text) = object.string(member).map(|text| text.trim().to_owned())
    {
        object.set(member, text);
    }
}

fn trim_each(answer: &mut Value, list: &str, members: &[&str]) {
    let items = answer.as_object_mut().and_then(|answer| answer.get_mut(list)).and_then(Value::as_array_mut);
    for item in items.into_iter().flatten() {
        for member in members {
            trim(item.as_object_mut(), member);
        }
    }
}

/// Reads a plan phase's answer; its interfaces, test methods and problem reasons are trimmed before they are judged.
pub(crate) fn read_plan(text: &str) -> Result<PlanOutput> {
    let mut answer = parse(text)?;
    trim_each(&mut answer, "scenarios", &["interface", "testMethod"]);
    trim_each(&mut answer, "scenarioProblems", &["reason"]);
    decode("planOutput", answer)
}

/// Reads a judge's answer; its feedback is trimmed before it is judged.
pub(crate) fn read_verdict(text: &str) -> Result<EvaluationVerdict> {
    let mut answer = parse(text)?;
    trim(answer.as_object_mut(), "feedback");
    decode("evaluationVerdict", answer)
}

/// Reads a probe writer's answer.
pub(crate) fn read_probes_output(text: &str) -> Result<EvaluationProbesOutput> {
    decode("evaluationProbesOutput", parse(text)?)
}

/// Reads a pull request review's answer.
pub(crate) fn read_pull_review(text: &str) -> Result<PullReview> {
    decode("pullReview", parse(text)?)
}
