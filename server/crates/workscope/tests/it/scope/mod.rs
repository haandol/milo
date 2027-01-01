//! The rules on business meaning, answered as recorded.

mod analysis;
mod evidence;
mod ontology;
mod verification;

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{Analysis, BusinessModel, DevelopmentCheck, Evidence, Importance, Ontology, WorkScope};
use domain::REQUEST_STATEMENT_PATH;
use jsjson::{Object, Value};
use serde::{Deserialize, Serialize};
use workscope::scope::*;

use crate::recorded::{Recording, decode};

static RECORDING: LazyLock<Recording> =
    LazyLock::new(|| Recording::new(include_str!("../../../testdata/scope/typescript-cases.json"), answer));

/// The recording writes each snapshot once and names it by key.
static SNAPSHOTS: LazyLock<HashMap<String, RuntimeSnapshot>> =
    LazyLock::new(|| decode(RECORDING.root.member("snapshots")));

fn snapshot(key: &str) -> &'static RuntimeSnapshot {
    SNAPSHOTS.get(key).unwrap_or_else(|| panic!("no snapshot {key:?}"))
}

/// What a work scope is judged against, as the recording writes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Given {
    snapshot: String,
    baseline_id: String,
    ontology_enabled: bool,
    #[serde(default)]
    ontology: Option<Ontology>,
    affected_paths: Vec<String>,
    importance: Importance,
    checks: Vec<DevelopmentCheck>,
    #[serde(default)]
    statement: Option<RuntimeSnapshotFile>,
    #[serde(default)]
    approved_scope: Option<GivenApproval>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GivenApproval {
    context_ids: HashSet<String>,
    rule_ids: HashSet<String>,
    handoff_ids: HashSet<String>,
}

impl Given {
    fn problems(&self, scope: Option<&WorkScope>) -> Vec<String> {
        let approved_scope = self.approved_scope.as_ref().map(|approved| ApprovedScope {
            context_ids: approved.context_ids.clone(),
            rule_ids: approved.rule_ids.clone(),
            handoff_ids: approved.handoff_ids.clone(),
        });
        let context = Context {
            snapshot: snapshot(&self.snapshot),
            baseline_id: &self.baseline_id,
            ontology_enabled: self.ontology_enabled,
            ontology: self.ontology.as_ref(),
            affected_paths: &self.affected_paths,
            importance: self.importance,
            checks: &self.checks,
            statement: self.statement.as_ref(),
            approved_scope: approved_scope.as_ref(),
        };
        problems(scope, &context)
    }
}

/// What the rules answer for an analysis candidate.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnalysisAnswer {
    work_scope_problems: Vec<String>,
    bug_discrepancy_problems: Vec<String>,
    preserved_change_problems: Vec<String>,
    stated_element_ids: Vec<String>,
    proposed_context_ids: Vec<String>,
}

impl AnalysisAnswer {
    fn problems(self) -> Vec<String> {
        [self.work_scope_problems, self.bug_discrepancy_problems, self.preserved_change_problems].concat()
    }
}

/// What the rules answer for an ontology candidate.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OntologyAnswer {
    concept_evidence_problems: Vec<String>,
    business_model_problems: Vec<String>,
}

impl OntologyAnswer {
    fn problems(self) -> Vec<String> {
        [self.concept_evidence_problems, self.business_model_problems].concat()
    }
}

/// The meaning of two ontologies and whether they cite the same bytes.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelocationAnswer {
    before: String,
    after: String,
    same_ontology_evidence: bool,
}

/// Reads an ontology. A candidate, unlike a record, states no status.
fn ontology(value: &Value) -> Ontology {
    let mut ontology = value.as_object().unwrap().clone();
    if !ontology.has("status") {
        ontology.set("status", "candidate");
    }
    decode(&ontology.into())
}

fn answer(call: &str, args: &Value) -> Value {
    fn json(answer: impl Serialize) -> Value {
        jsjson::to_value(&answer).unwrap()
    }
    let text = |key: &str| args.as_object().map_or_else(String::new, |args: &Object| args.text(key));
    match call {
        "analysis" => {
            let analysis: Analysis = decode(args.member("analysis"));
            let given: Given = decode(args.member("context"));
            let scope = analysis.work_scope.as_ref();
            json(AnalysisAnswer {
                work_scope_problems: given.problems(scope),
                bug_discrepancy_problems: bug_discrepancy_problems(&analysis, snapshot(&given.snapshot)),
                preserved_change_problems: preserved_change_problems(&analysis),
                stated_element_ids: stated_element_ids(scope),
                proposed_context_ids: proposed_context_ids(scope),
            })
        }
        "workScopeProblems" => {
            let scope: Option<WorkScope> = decode(args.member("scope"));
            json(decode::<Given>(args.member("context")).problems(scope.as_ref()))
        }
        "ontology" => {
            let ontology = ontology(args.member("ontology"));
            let snapshot = snapshot(&text("snapshot"));
            json(OntologyAnswer {
                concept_evidence_problems: concept_evidence_problems(&ontology, snapshot),
                business_model_problems: business_model_problems(&ontology, snapshot),
            })
        }
        "relocation" => {
            let (before, after) = (ontology(args.member("before")), ontology(args.member("after")));
            json(RelocationAnswer {
                before: ontology_meaning(&before),
                after: ontology_meaning(&after),
                same_ontology_evidence: same_ontology_evidence(&before, &after),
            })
        }
        "adoptedMeaningDifferences" => {
            let (scope, model): (WorkScope, Ontology) =
                (decode(args.member("scope")), ontology(args.member("model")));
            let by_statement = text("proposed") == "statement";
            json(adopted_meaning_differences(&scope, &model, |evidence| {
                by_statement && evidence.iter().any(|citation| citation.path == REQUEST_STATEMENT_PATH)
            }))
        }
        "unresolvedBusinessContracts" => {
            let model: BusinessModel = decode(args.member("model"));
            let context_ids: Vec<String> = decode(args.member("contextIds"));
            json(unresolved_business_contracts(&model, &context_ids))
        }
        "validEvidence" => {
            let evidence: Vec<Evidence> = decode(args.member("evidence"));
            json(valid_evidence(&evidence, snapshot(&text("snapshot"))))
        }
        "hasAcceptedContractEvidence" => {
            let evidence: Vec<Evidence> = decode(args.member("evidence"));
            json(has_accepted_contract_evidence(&evidence, snapshot(&text("snapshot"))))
        }
        _ => panic!("the recording calls an unknown rule {call:?}"),
    }
}

fn names(problems: &[String], text: &str) -> bool {
    problems.iter().any(|problem| problem.contains(text))
}

fn has(problems: &[String], problem: &str) -> bool {
    problems.iter().any(|item| item == problem)
}

#[test]
fn every_recorded_rule_call_is_answered_as_recorded() {
    RECORDING.replay_all(150);
}
