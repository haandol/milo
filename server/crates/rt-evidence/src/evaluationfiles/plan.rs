use std::collections::BTreeSet;

use base::{Result, ResultExt};
use cruntime::{
    BusinessScenario, EEncoding, EvaluationPlan, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind,
    RuntimeSnapshotFileMode,
};
use rt_prompts::{EvaluatedScenario, EvaluationDocument};
use sha2::{Digest, Sha256};

use crate::invalid_input;

/// The only file an evaluator's workspace starts with.
pub const PLAN_FILE: &str = "PLAN.json";

/// The evaluator's whole input: every scenario of the adopted plan, in the plan's order, with its approved wording from
/// the frozen scope, its interface and its test method. The plan's free-text notes and re-plan feedback, written by a
/// planner that read the code and, on a re-plan, the candidate, stay out, as does everything else of the request, the
/// repository and the candidate. A plan that names a scenario twice or names one the scope does not approve is invalid
/// input.
pub fn evaluation_document(plan: &EvaluationPlan, approved: &[BusinessScenario]) -> Result<EvaluationDocument> {
    let mut named = BTreeSet::new();
    let mut scenarios = Vec::with_capacity(plan.scenarios.len());
    for planned in &plan.scenarios {
        let wording = approved.iter().find(|scenario| scenario.id == planned.scenario_id);
        let Some(scenario) = wording.filter(|scenario| named.insert(&scenario.id)) else {
            return Err(invalid_input());
        };
        scenarios.push(EvaluatedScenario {
            scenario_id: scenario.id.clone(),
            criterion: scenario.criterion.clone(),
            input: scenario.input.clone(),
            expected_outcome: scenario.expected_outcome.clone(),
            behavior: scenario.behavior,
            interface: planned.interface.clone(),
            test_method: planned.test_method.clone(),
        });
    }
    Ok(EvaluationDocument { scenarios })
}

/// A start point that holds only the plan file, so the evaluator's workspace has nothing of the repository. The file is
/// the document as JSON indented by two spaces with a final newline, under the all-zero commit.
pub fn plan_snapshot(document: &EvaluationDocument) -> Result<RuntimeSnapshot> {
    let content = serde_json::to_string_pretty(document).context("write the plan file")? + "\n";
    let file = RuntimeSnapshotFile {
        path: PLAN_FILE.into(),
        digest: hex::encode(Sha256::digest(&content)),
        content: Some(content),
        mode: Some(RuntimeSnapshotFileMode::The100644),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    };
    Ok(RuntimeSnapshot { sha: "0".repeat(40), complete: true, files: vec![file] })
}
