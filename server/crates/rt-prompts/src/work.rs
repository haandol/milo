//! The prompt of a task's model work.

mod texts;

use base::Result;
use cruntime::{Nullable, RuntimeReviewEvidenceSessionProfileStage as Kind, RuntimeWorkInput, WorkflowHandoff};
use domain::{DevelopmentCheck, REQUEST_STATEMENT_PATH, WorkflowStep, request_statement_text};
use jsjson::{Object, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::BOUNDARY;
use crate::coverage::previous_baseline;
use crate::data::{data, line};
use crate::files::{FileListing, list_files};

/// One artifact delivered to a workflow step: its identity, the digest the runner computed and its value, which may be
/// an explicit null.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub digest: String,
    pub value: Value,
}

/// The dispatched workflow step of a task. Its values and digests are supplied by the native runner, never by a
/// candidate's claimed trace.
pub struct WorkflowContext<'a> {
    pub step: &'a WorkflowStep,
    pub artifacts: &'a [Artifact],
    pub handoffs: &'a [WorkflowHandoff],
    pub read_only: bool,
}

/// What a work prompt receives besides the fixed work input.
#[derive(Default)]
pub struct WorkOptions<'a> {
    /// The dispatched workflow step; None for a task that runs without one.
    pub workflow: Option<WorkflowContext<'a>>,
    /// The checks of the factory definition the runner confirmed in its own isolation before a baseline's import,
    /// possibly none; None when it confirmed nothing. The import documents them with the registered checks and runs no
    /// repository command itself, since only that isolation runs a command no one has confirmed. Other task kinds never
    /// receive them.
    pub verified_checks: Option<&'a [DevelopmentCheck]>,
}

/// The prompt of a task's model work: the boundary, what the task's kind must do, the instructions its round and
/// workflow step add, and the fixed context as data. The fixed context identifies the snapshot's files by path alone
/// with a note for each exception, or by the size of its directories when they are many, never by their content or
/// digest: the runner sets the digest of a cited file itself. A change also gets only the adopted plan's revision,
/// notes and scenarios, never an evaluation probe. A workflow step's artifact that the fixed context already holds is
/// named by its fields instead of repeated.
pub fn work_prompt(input: &RuntimeWorkInput, options: &WorkOptions) -> Result<String> {
    let change = input.run.kind == Kind::Change;
    let step = options.workflow.as_ref();
    let files = list_files(&input.snapshot.files)?;

    let mut sections = vec![BOUNDARY.to_owned()];
    sections.push(match step {
        Some(step) if step.read_only && change => texts::READ_ONLY_CHANGE.to_owned(),
        _ => action(input),
    });
    let mut say = |applies: bool, text: &str| {
        if applies {
            sections.push(text.to_owned());
        }
    };
    say(change && input.plan.is_value(), texts::PLANNED_BUILD);
    say(change && stated(&input.evaluation_feedback), texts::EVALUATION_FEEDBACK);
    say(input.repair_evidence.is_value(), texts::REPAIR_ROUND);
    let continues = change && !input.run.changes.is_empty();
    say(continues, texts::CONTINUING_ROUND);
    let is_read_only = step.is_some_and(|step| step.read_only);
    say(continues && input.plan.is_value() && !is_read_only, texts::EARLIER_TESTS);
    say(true, texts::FIXED_WORKFLOW);
    say(files.counted, texts::COUNTED_FILES);
    if let Some(step) = step {
        let mode = if step.read_only { texts::READ_ONLY_STEP } else { texts::CHANGING_STEP };
        sections.push(format!("{}{mode}", texts::STEP));
        sections.push(format!("Dispatched workflow step and delivered artifacts (data):\n{}", step_data(step)?));
    }
    let context = line(fixed_context(input, options, files)?)?;
    sections.push(format!("Fixed context (data):\n{context}"));
    Ok(sections.join("\n\n"))
}

/// What a task of the input's kind must do.
fn action(input: &RuntimeWorkInput) -> String {
    match input.run.kind {
        Kind::Review => {
            let pattern = input.review.as_ref().and_then(|review| review.pattern.as_ref());
            let checks = pattern.and_then(|pattern| pattern.check_required_causes.as_ref());
            let mut paragraphs = texts::REVIEW.to_vec();
            if checks.is_some_and(|causes| !causes.is_empty()) {
                paragraphs.push(texts::CHECK_REQUIRED);
            }
            paragraphs.join("\n\n")
        }
        Kind::Baseline => texts::BASELINE.to_owned(),
        Kind::Ontology => texts::ONTOLOGY.to_owned(),
        Kind::Analysis => {
            let limit =
                input.provider_limits.get().map(|limits| commit_limit(limits.commit_files)).unwrap_or_default();
            [
                texts::ANALYSIS,
                texts::SCOPE_RULES,
                texts::SCENARIOS,
                texts::VERIFICATION,
                texts::CONFLICTS,
                texts::STATED_BY_THE_REQUEST,
                &format!("{}{limit}{}", texts::SUBTASKS, texts::DISCOVERIES),
                texts::TICKET_REVIEW,
            ]
            .join("\n\n")
        }
        Kind::Decision if input.returned_decision.is_value() => {
            format!("{}\n\n{}", texts::DECISION, texts::REDRAFT)
        }
        Kind::Decision => texts::DECISION.to_owned(),
        Kind::Change => texts::CHANGE.to_owned(),
    }
}

fn commit_limit(files: i64) -> String {
    format!(
        " The connected source provider takes at most {files} changed files in one commit (providerLimits.commitFiles), and a change past that is not published: when the change is expected to touch more files, return subtasks so that each one changes no more than that."
    )
}

/// Whether an optional text is there and not empty.
pub(crate) fn stated(text: &Nullable<String>) -> bool {
    text.get().is_some_and(|text| !text.is_empty())
}

fn step_data(step: &WorkflowContext) -> Result<String> {
    let artifacts: Vec<String> = step.artifacts.iter().map(delivered).collect::<Result<_>>()?;
    Ok(format!(
        r#"{{"step":{},"artifacts":[{}],"handoffs":{},"readOnly":{}}}"#,
        jsjson::encode(step.step)?,
        artifacts.join(","),
        jsjson::encode(step.handoffs)?,
        step.read_only
    ))
}

/// The fields of the fixed context that hold the value of a fixed artifact; none for one it does not hold.
fn context_fields(artifact: &str) -> &'static [&'static str] {
    match artifact {
        "fixed_source" => &["sourceSha", "files", "fileNotes"],
        "fixed_request" => &["request"],
        "fixed_ontology" => &["ontology"],
        "fixed_analysis" => &["analysis"],
        "fixed_review" => &["review"],
        _ => &[],
    }
}

/// A step's artifact as its prompt carries it. The fixed context follows it, so an artifact the context holds is given
/// by its identity, its digest and the context's fields; an explicit null stays one.
fn delivered(artifact: &Artifact) -> Result<String> {
    let fields = context_fields(&artifact.id);
    let object = Object::new().with("id", &artifact.id).with("digest", &artifact.digest);
    if !fields.is_empty() && !artifact.value.is_null() {
        return line(object.with("contextFields", Value::from(fields)));
    }
    line(object.with("value", &artifact.value))
}

fn fixed_context(input: &RuntimeWorkInput, options: &WorkOptions, files: FileListing) -> Result<Object> {
    let (kind, profile) = (input.run.kind, &input.run.profile);
    let mut context = Object::new().with("request", data(&input.request)?);
    if kind == Kind::Analysis {
        let fixed = input.ticket_review.as_ref().and_then(|review| review.fixed.as_ref());
        context.set("ticketRequest", input.ticket_review.is_some());
        context.set("fixedTicketReview", data(&fixed)?);
    }
    let statement = input.request.as_ref().map(|request| {
        let text = request_statement_text(&request.title, &request.body);
        let digest = hex::encode(Sha256::digest(&text));
        Object::new().with("path", REQUEST_STATEMENT_PATH).with("digest", digest).with("text", text)
    });
    context.set("requestStatement", Value::or_null(statement));
    context.set("analysis", data(&input.analysis)?);
    context.set("review", data(&input.review)?);
    context.set("reviewGuidance", data(&input.review_guidance)?);
    context.set("sourceSha", &input.snapshot.sha);
    context.set("files", files.files);
    context.set("fileNotes", files.notes);
    context.set("decisions", data(&input.decisions)?);
    if let Some(returned) = input.returned_decision.get() {
        context.set("returnedDecision", data(returned)?);
    }
    context.set("ontology", data(&input.ontology)?);
    context.set("ontologyEnabled", input.project.ontology_enabled);
    context.set("previousOntology", data(&input.previous_ontology)?);
    context.set("workflow", data(&profile.workflow)?);
    context.set("checks", data(&profile.checks)?);
    if let Some(verified) = options.verified_checks.filter(|_| kind == Kind::Baseline) {
        context.set("verifiedChecks", data(verified)?);
    }
    context.set("requiredCi", data(&profile.required_ci)?);
    context.set("harness", &profile.harness_instructions);
    context.set("repairEvidence", data(&input.repair_evidence)?);
    context.set("previousAgentSummary", data(&input.previous_failure)?);
    context.set("previousBaseline", previous_baseline(input)?);
    if kind == Kind::Change {
        let plan = match input.plan.get() {
            None => Value::Null,
            Some(plan) => Object::new()
                .with("revision", plan.revision)
                .with("notes", &plan.notes)
                .with("scenarios", data(&plan.scenarios)?)
                .into(),
        };
        context.set("adoptedPlan", plan);
        context.set("evaluationFeedback", data(&input.evaluation_feedback)?);
    }
    Ok(context)
}
