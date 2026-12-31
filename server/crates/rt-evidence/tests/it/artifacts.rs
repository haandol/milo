use std::collections::BTreeMap;

use cruntime::{Candidate, RuntimeError, RuntimeWorkInput, WorkflowStep};
use domain::Stage;
use fingerprint::fingerprint;
use js::decode_base64;
use jsjson::{Object, Value, to_value};
use rt_evidence::workflowartifacts::{
    ANALYSIS_CANDIDATE, Artifact, BASELINE_CANDIDATE, CHANGE_CANDIDATE, DECISION_CANDIDATE,
    DEVELOPMENT_CHECK_RESULTS, ONTOLOGY_CANDIDATE, REVIEW_CANDIDATE, candidate_artifact, candidate_artifacts,
    checkable_answer, delivered, fixed_artifacts, input_bindings, is_built_in, is_fixed, new_artifact,
    output_bindings, source_digest,
};
use rt_workspace::{File, Tree};
use serde::Deserialize;

use crate::fixture::{assert_refused, plain, strings};

const FIXED: [&str; 8] = [
    "fixed_source",
    "fixed_profile",
    "adopted_baseline",
    "fixed_request",
    "fixed_ontology",
    "fixed_analysis",
    "decision_approvals",
    "fixed_review",
];

/// What was recorded for fixed inputs.
#[derive(Deserialize)]
struct Recorded {
    fixed: Vec<FixedInput>,
    candidates: Vec<ParsedCandidate>,
    source: Source,
}

#[derive(Deserialize)]
struct FixedInput {
    input: Value,
    artifacts: BTreeMap<String, Digested>,
}

#[derive(Deserialize)]
struct ParsedCandidate {
    candidate: Value,
    artifacts: BTreeMap<String, Digested>,
}

#[derive(Deserialize)]
struct Digested {
    value: Value,
    digest: String,
}

#[derive(Deserialize)]
struct Source {
    files: Vec<SourceFile>,
    digest: String,
}

#[derive(Deserialize)]
struct SourceFile {
    path: String,
    /// The bytes in base64.
    content: String,
    executable: bool,
}

fn recorded() -> Recorded {
    jsjson::decode(include_bytes!("../../testdata/typescript-artifacts.json")).unwrap()
}

/// The analysis is exactly as the input holds it; a missing ontology, review or baseline is null.
#[test]
fn canonical_artifacts_keep_the_fixed_inputs_identities_and_nulls() {
    for item in recorded().fixed {
        let work: RuntimeWorkInput = cruntime::decode(item.input.to_json().as_bytes()).unwrap();
        let artifacts = fixed_artifacts(&work).unwrap();
        assert!(artifacts.keys().eq(item.artifacts.keys()));
        for (id, want) in &item.artifacts {
            let got = &artifacts[id];
            assert_eq!(got.id, *id);
            assert_eq!(plain(&got.value), plain(&want.value), "{id}");
            assert_eq!(got.digest, want.digest, "{id}");
        }
        let analysis = to_value(&work.analysis.get()).unwrap();
        assert_eq!(artifacts["fixed_analysis"].digest, fingerprint(&analysis).unwrap());
        assert!(artifacts["fixed_ontology"].value.is_null());
        assert!(artifacts["fixed_review"].value.is_null());
    }
}

#[test]
fn companion_artifacts_come_from_the_parsed_candidates_fields() {
    for item in recorded().candidates {
        let candidate: Candidate = cruntime::decode(item.candidate.to_json().as_bytes()).unwrap();
        let values = candidate_artifacts(&candidate).unwrap();
        assert!(values.keys().copied().eq(item.artifacts.keys().map(String::as_str)));
        assert_eq!(values[candidate_artifact(candidate.kind)], to_value(&candidate).unwrap());
        for (id, want) in &item.artifacts {
            let got = &values[id.as_str()];
            assert_eq!(plain(got), plain(&want.value), "{id}");
            assert_eq!(fingerprint(got).unwrap(), want.digest, "{id}");
        }
    }
}

#[test]
fn a_candidate_without_a_companions_field_delivers_it_empty() {
    let companions = |kind| {
        let mut values = candidate_artifacts(&Candidate::new(kind)).unwrap();
        values.remove(candidate_artifact(kind)).unwrap();
        values.into_iter().map(|(id, value)| (id, value.to_json())).collect::<Vec<_>>()
    };
    let empty = |id| (id, "[]".to_owned());
    assert_eq!(companions(Stage::Baseline), [empty("coverage")]);
    assert_eq!(companions(Stage::Ontology), [empty("source_evidence")]);
    assert_eq!(companions(Stage::Analysis), [empty("check_candidates"), empty("source_evidence")]);
    assert_eq!(companions(Stage::Decision), [empty("prerequisites"), empty("verification")]);
    assert_eq!(companions(Stage::Change), [("change_scope", "{}".to_owned())]);
    assert_eq!(companions(Stage::Review), []);
}

#[test]
fn a_tree_has_the_recorded_digest_which_covers_the_execute_bit() {
    let source = recorded().source;
    let file = |file: &SourceFile| {
        let bytes = decode_base64(&file.content).into();
        (file.path.clone(), File { bytes, executable: file.executable })
    };
    let mut tree: Tree = source.files.iter().map(file).collect();
    assert_eq!(source_digest(&tree).unwrap(), source.digest);
    assert_eq!(source_digest(&Tree::new()).unwrap(), fingerprint(&[(); 0]).unwrap());
    let changed = tree.get_mut("B").unwrap();
    changed.executable = !changed.executable;
    assert_ne!(source_digest(&tree).unwrap(), source.digest);
}

#[test]
fn only_artifacts_that_still_hold_their_digested_values_are_delivered() {
    let note = |summary: &str| Value::from(Object::new().with("summary", summary));
    let mut available: BTreeMap<String, Artifact> = [
        new_artifact("fixed_source", &Object::new().with("sha", "a")).unwrap(),
        new_artifact("writer_note", &note("Partial work.")).unwrap(),
        new_artifact("fixed_review", &Value::Null).unwrap(),
    ]
    .into_iter()
    .map(|artifact| (artifact.id.clone(), artifact))
    .collect();
    let got = delivered(&strings(&["writer_note", "fixed_review", "fixed_source"]), &available).unwrap();
    assert_eq!(got, ["writer_note", "fixed_review", "fixed_source"].map(|id| available[id].clone()));

    let bound: Vec<_> = got.iter().map(|artifact| (artifact.id.as_str(), artifact.digest.as_str())).collect();
    let (inputs, outputs) = (input_bindings(&got), output_bindings(&got));
    assert!(inputs.iter().map(|input| (input.id.as_str(), input.digest.as_str())).eq(bound.iter().copied()));
    assert!(outputs.iter().map(|output| (output.id.as_str(), output.digest.as_str())).eq(bound.iter().copied()));

    let missing = strings(&["fixed_source", "change_candidate"]);
    assert_refused(delivered(&missing, &available), RuntimeError::NotReady);
    available.get_mut("writer_note").unwrap().value = note("Checks passed.");
    assert_refused(delivered(&strings(&["writer_note"]), &available), RuntimeError::NotReady);
}

fn step(outputs: &[&str]) -> WorkflowStep {
    WorkflowStep { id: "writer".into(), outputs: strings(outputs), ..WorkflowStep::new(Stage::Change) }
}

fn change(scope_changed: Option<bool>) -> Candidate {
    Candidate { scope_changed, ..Candidate::new(Stage::Change) }
}

#[test]
fn a_complete_answer_of_a_modifying_step_is_due_for_its_checks() {
    let step = step(&[CHANGE_CANDIDATE, "writer_note", DEVELOPMENT_CHECK_RESULTS]);
    let checkable = |candidate: &Candidate| checkable_answer(&step, Some(candidate), &strings(&["writer_note"]));
    assert!(checkable(&change(Some(false))));
    assert!(checkable(&change(None)), "scope unreported");
    assert!(!checkable(&change(Some(true))), "scope changed");
    assert!(!checkable(&Candidate::new(Stage::Analysis)), "another stage");
    assert!(!checkable_answer(&step, None, &strings(&["writer_note"])), "missing candidate");
}

#[test]
fn an_answer_delivers_exactly_the_public_artifacts_its_step_declares() {
    let declaring = step(&[CHANGE_CANDIDATE, "writer_note", DEVELOPMENT_CHECK_RESULTS]);
    for artifacts in [
        &[][..],
        &["writer_note", "fixed_analysis"],
        &["writer_note", DEVELOPMENT_CHECK_RESULTS],
        &["writer_note", "change_scope"],
        &["writer_note", CHANGE_CANDIDATE],
        &["writer_note", "undeclared"],
        &["writer_note", "writer_note"],
    ] {
        assert!(!checkable_answer(&declaring, Some(&change(Some(false))), &strings(artifacts)), "{artifacts:?}");
    }
    // A step that declares a fixed output still cannot take one from the model.
    let declaring = step(&[CHANGE_CANDIDATE, "fixed_analysis"]);
    assert!(!checkable_answer(&declaring, Some(&change(Some(false))), &strings(&["fixed_analysis"])));
}

#[test]
fn the_fixed_and_built_in_artifacts_are_reserved() {
    for id in FIXED {
        assert!(is_fixed(id) && !is_built_in(id), "{id}");
    }
    let candidates = [
        (Stage::Baseline, BASELINE_CANDIDATE, "baseline_candidate"),
        (Stage::Ontology, ONTOLOGY_CANDIDATE, "ontology_candidate"),
        (Stage::Analysis, ANALYSIS_CANDIDATE, "analysis"),
        (Stage::Decision, DECISION_CANDIDATE, "decision_candidate"),
        (Stage::Change, CHANGE_CANDIDATE, "change_candidate"),
        (Stage::Review, REVIEW_CANDIDATE, "review_candidate"),
    ];
    for (stage, constant, id) in candidates {
        assert_eq!((candidate_artifact(stage), constant), (id, id));
        assert!(is_built_in(id) && !is_fixed(id), "{id}");
    }
    let companions = [
        "coverage",
        "source_evidence",
        "check_candidates",
        "verification",
        "prerequisites",
        "development_check_results",
        "change_scope",
    ];
    for id in companions {
        assert!(is_built_in(id) && !is_fixed(id), "{id}");
    }
    assert!(!is_built_in("writer_note") && !is_fixed("writer_note"));
}
