//! The artifacts a workflow passes between its steps: the canonical artifacts of the fixed work input, the companion
//! artifacts the runner derives from a parsed candidate, the digests that bind each delivery, and the judgement of when
//! a modifying step's answer is due for its checks.
//!
//! Artifact values and digests are always the runner's own; a step's claimed trace never supplies them.

use std::collections::BTreeMap;

use base::Result;
use cruntime::{
    Candidate, EEncoding, Evidence, RuntimeError, RuntimeSnapshotFileKind, RuntimeSnapshotFileMode,
    RuntimeWorkInput, RuntimeWorkInputDecision, RuntimeWorkInputRunDecisionRevision,
    RuntimeWorkflowObservationInputArtifact, RuntimeWorkflowObservationOutputArtifact, WorkflowStep,
};
use domain::Stage;
use fingerprint::fingerprint;
use jsjson::{Object, Value, to_value};
use rt_process::RuntimeFailure;
pub use rt_prompts::Artifact;
use rt_workspace::{Tree, in_walk_order};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const BASELINE_CANDIDATE: &str = "baseline_candidate";
pub const ONTOLOGY_CANDIDATE: &str = "ontology_candidate";
pub const ANALYSIS_CANDIDATE: &str = "analysis";
pub const DECISION_CANDIDATE: &str = "decision_candidate";
pub const CHANGE_CANDIDATE: &str = "change_candidate";
pub const REVIEW_CANDIDATE: &str = "review_candidate";

/// The artifact the runner produces from the registered commands it actually ran.
pub const DEVELOPMENT_CHECK_RESULTS: &str = "development_check_results";

const COVERAGE: &str = "coverage";
const SOURCE_EVIDENCE: &str = "source_evidence";
const CHECK_CANDIDATES: &str = "check_candidates";
const VERIFICATION: &str = "verification";
const PREREQUISITES: &str = "prerequisites";
const CHANGE_SCOPE: &str = "change_scope";

/// The artifact a candidate of the stage is delivered as.
pub fn candidate_artifact(stage: Stage) -> &'static str {
    match stage {
        Stage::Baseline => BASELINE_CANDIDATE,
        Stage::Ontology => ONTOLOGY_CANDIDATE,
        Stage::Analysis => ANALYSIS_CANDIDATE,
        Stage::Decision => DECISION_CANDIDATE,
        Stage::Change => CHANGE_CANDIDATE,
        Stage::Review => REVIEW_CANDIDATE,
    }
}

/// Whether the identity names a canonical artifact of the fixed work input; no step may mint one.
pub fn is_fixed(id: &str) -> bool {
    matches!(
        id,
        "fixed_source"
            | "fixed_profile"
            | "adopted_baseline"
            | "fixed_request"
            | "fixed_ontology"
            | "fixed_analysis"
            | "decision_approvals"
            | "fixed_review"
    )
}

/// Whether the identity names an artifact the runner derives itself: a candidate, a companion of one, or the
/// development check results. A step's public artifacts never take one of these identities.
pub fn is_built_in(id: &str) -> bool {
    matches!(
        id,
        BASELINE_CANDIDATE
            | ONTOLOGY_CANDIDATE
            | ANALYSIS_CANDIDATE
            | DECISION_CANDIDATE
            | CHANGE_CANDIDATE
            | REVIEW_CANDIDATE
            | COVERAGE
            | SOURCE_EVIDENCE
            | CHECK_CANDIDATES
            | VERIFICATION
            | PREREQUISITES
            | DEVELOPMENT_CHECK_RESULTS
            | CHANGE_SCOPE
    )
}

/// Whether the identity names a public artifact of the step, which its model reports itself: a declared output that is
/// neither fixed nor built in.
pub fn is_public(step: &WorkflowStep, id: &String) -> bool {
    step.outputs.contains(id) && !is_fixed(id) && !is_built_in(id)
}

/// The artifact holding the value, with the value's fingerprint as its digest.
pub fn new_artifact<T: Serialize + ?Sized>(id: &str, value: &T) -> Result<Artifact> {
    let value = to_value(value)?;
    Ok(Artifact { id: id.into(), digest: fingerprint(&value)?, value })
}

#[derive(Serialize)]
struct FixedSource<'a> {
    sha: &'a str,
    complete: bool,
    files: Vec<SourceFile<'a>>,
}

/// A fixed snapshot file as the fixed source names it: everything but its content.
#[derive(Serialize)]
struct SourceFile<'a> {
    path: &'a str,
    digest: &'a str,
    encoding: EEncoding,
    kind: RuntimeSnapshotFileKind,
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<RuntimeSnapshotFileMode>,
}

#[derive(Serialize)]
struct AdoptedBaseline<'a> {
    id: &'a str,
}

#[derive(Serialize)]
struct DecisionApprovals<'a> {
    ids: &'a [String],
    revisions: &'a [RuntimeWorkInputRunDecisionRevision],
    decisions: &'a [RuntimeWorkInputDecision],
}

/// The canonical artifacts of the fixed work input, by identity. They keep the input's identities and its nulls: an
/// absent analysis or review is an explicit null, and a run without an adopted baseline has a null `adopted_baseline`.
/// The source names the snapshot's files without their content.
pub fn fixed_artifacts(work: &RuntimeWorkInput) -> Result<BTreeMap<String, Artifact>> {
    let (snapshot, run) = (&work.snapshot, &work.run);
    let files = snapshot.files.iter().map(|file| SourceFile {
        path: &file.path,
        digest: &file.digest,
        encoding: file.encoding,
        kind: file.kind,
        reason: file.reason.as_deref(),
        mode: file.mode,
    });
    let source = FixedSource { sha: &snapshot.sha, complete: snapshot.complete, files: files.collect() };
    let approvals = DecisionApprovals {
        ids: &run.decision_ids,
        revisions: &run.decision_revisions,
        decisions: &work.decisions,
    };
    let artifacts = [
        new_artifact("fixed_source", &source)?,
        new_artifact("fixed_profile", &run.profile)?,
        new_artifact("adopted_baseline", &run.baseline_id.as_deref().map(|id| AdoptedBaseline { id }))?,
        new_artifact("fixed_request", &work.request)?,
        new_artifact("fixed_ontology", &work.ontology)?,
        new_artifact("fixed_analysis", &work.analysis.get())?,
        new_artifact("decision_approvals", &approvals)?,
        new_artifact("fixed_review", &work.review)?,
    ];
    Ok(artifacts.into_iter().map(|artifact| (artifact.id.clone(), artifact)).collect())
}

/// The values of the artifacts a parsed candidate delivers, by identity: the candidate itself under its stage's
/// artifact, and its companions from its public fields, never from the graph's output declarations. A baseline delivers
/// its coverage; an ontology the evidence of its concepts, relations and business model as `source_evidence`; an
/// analysis its evidence and check candidates; a decision its verification and prerequisites; a change whether it
/// changed the scope.
pub fn candidate_artifacts(candidate: &Candidate) -> Result<BTreeMap<&'static str, Value>> {
    let mut values = BTreeMap::from([(candidate_artifact(candidate.kind), to_value(candidate)?)]);
    match candidate.kind {
        Stage::Baseline => {
            values.insert(COVERAGE, to_value(candidate.coverage.as_deref().unwrap_or_default())?);
        }
        Stage::Ontology => {
            values.insert(SOURCE_EVIDENCE, to_value(&ontology_evidence(candidate))?);
        }
        Stage::Analysis => {
            let analysis = candidate.analysis.as_ref();
            let evidence = analysis.map_or(&[][..], |analysis| &analysis.evidence);
            let checks = analysis.map_or(&[][..], |analysis| &analysis.check_candidates);
            values.insert(SOURCE_EVIDENCE, to_value(evidence)?);
            values.insert(CHECK_CANDIDATES, to_value(checks)?);
        }
        Stage::Decision => {
            values.insert(VERIFICATION, to_value(candidate.verification.as_deref().unwrap_or_default())?);
            values.insert(PREREQUISITES, to_value(candidate.prerequisites.as_deref().unwrap_or_default())?);
        }
        Stage::Change => {
            let mut scope = Object::new();
            if let Some(changed) = candidate.scope_changed {
                scope.set("scopeChanged", changed);
            }
            values.insert(CHANGE_SCOPE, scope.into());
        }
        Stage::Review => {}
    }
    Ok(values)
}

/// Every piece of evidence of an ontology candidate in order: its concepts, its relations, and its business model's
/// contexts, rules, steps, handoffs and coverage (contexts, rules, flows, handoffs).
fn ontology_evidence(candidate: &Candidate) -> Vec<&Evidence> {
    let mut evidence: Vec<&Evidence> = Vec::new();
    evidence.extend(candidate.concepts.iter().flatten().flat_map(|concept| &concept.evidence));
    evidence.extend(candidate.relations.iter().flatten().flat_map(|relation| &relation.evidence));
    if let Some(model) = &candidate.business_model {
        evidence.extend(model.contexts.iter().flat_map(|context| &context.evidence));
        evidence.extend(model.rules.iter().flat_map(|rule| &rule.evidence));
        evidence.extend(model.steps.iter().flat_map(|step| &step.evidence));
        evidence.extend(model.handoffs.iter().flat_map(|handoff| &handoff.evidence));
        let coverage = &model.coverage;
        evidence.extend(&coverage.contexts.evidence);
        evidence.extend(&coverage.rules.evidence);
        evidence.extend(&coverage.flows.evidence);
        evidence.extend(&coverage.handoffs.evidence);
    }
    evidence
}

/// Whether a turn's answer is a complete output of a modifying step that the step's checks are due for: a change
/// candidate that keeps the scope, permitted public artifacts only (declared by the step, not fixed, not built in, each
/// once), and every declared output except the development check results. Anything else ends the step's turns and is
/// judged after the session exactly as a one-shot answer would be. A missing candidate is an answer without one.
pub fn checkable_answer(step: &WorkflowStep, candidate: Option<&Candidate>, artifact_ids: &[String]) -> bool {
    if !candidate.is_some_and(|answer| answer.kind == Stage::Change && answer.scope_changed != Some(true)) {
        return false;
    }
    let mut delivered = vec![CHANGE_CANDIDATE, CHANGE_SCOPE];
    for id in artifact_ids {
        if !is_public(step, id) || delivered.contains(&id.as_str()) {
            return false;
        }
        delivered.push(id);
    }
    step.outputs.iter().all(|id| id == DEVELOPMENT_CHECK_RESULTS || delivered.contains(&id.as_str()))
}

#[derive(Serialize)]
struct TreeFile<'a> {
    path: &'a str,
    digest: String,
    executable: bool,
}

/// The fingerprint of a workspace tree: every file's path, the SHA-256 of its bytes and its execute bit, in the order a
/// sorted depth-first walk reads them.
pub fn source_digest(source: &Tree) -> Result<String> {
    let files = in_walk_order(source).into_iter().map(|(path, file)| TreeFile {
        path,
        digest: hex::encode(Sha256::digest(&file.bytes)),
        executable: file.executable,
    });
    fingerprint(&files.collect::<Vec<_>>())
}

/// The artifacts the identities name, in that order, each still holding the value its digest was taken of. A missing
/// artifact, or one whose value no longer matches its digest, is not ready.
pub fn delivered(ids: &[String], available: &BTreeMap<String, Artifact>) -> Result<Vec<Artifact>> {
    let deliver = |id| match available.get(id) {
        Some(artifact) if fingerprint(&artifact.value)? == artifact.digest => Ok(artifact.clone()),
        _ => Err(RuntimeFailure(RuntimeError::NotReady).into()),
    };
    ids.iter().map(deliver).collect()
}

/// The identities and digests of the artifacts a step received, as its observation records them.
pub fn input_bindings(artifacts: &[Artifact]) -> Vec<RuntimeWorkflowObservationInputArtifact> {
    let bind = |artifact: &Artifact| RuntimeWorkflowObservationInputArtifact {
        id: artifact.id.clone(),
        digest: artifact.digest.clone(),
    };
    artifacts.iter().map(bind).collect()
}

/// The identities and digests of the artifacts a step produced, as its observation records them.
pub fn output_bindings(artifacts: &[Artifact]) -> Vec<RuntimeWorkflowObservationOutputArtifact> {
    let bind = |artifact: &Artifact| RuntimeWorkflowObservationOutputArtifact {
        id: artifact.id.clone(),
        digest: artifact.digest.clone(),
    };
    artifacts.iter().map(bind).collect()
}
