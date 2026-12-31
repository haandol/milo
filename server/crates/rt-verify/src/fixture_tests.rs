use cruntime::{
    Candidate, CandidateCheck, Change, EEncoding, EvaluationProbe, EvaluationProbeFile, PlanOutput,
    PlannedScenario, ProbeReceiptBaseStatus, RuntimeWorkInput,
};
use domain::{Stage, validate_workflow};
use jsjson::{Object, arr, obj};

use crate::fixture::{
    analysis, business, change, evaluation, ontology, planning, repeated_evaluation, review, staged_workflow,
    titled, ui_evaluation, workflow_profile,
};
use crate::ontology::{sound, unsound};
use crate::scripts::{UI_ACCOUNT, UI_PORT, repository, web_app};

const BUN: &str = "/usr/local/bin/bun";

/// Every input the gate runs, made as the gate makes them, with stand-ins for what earlier rounds answer.
pub struct Inputs {
    pub change: Object,
    pub staged_workflow: Object,
    pub business: Object,
    pub planning: Object,
    pub evaluation: Object,
    pub repeated_evaluation: Object,
    pub ui_evaluation: Object,
    pub review: Object,
    pub ontology: Object,
}

impl Inputs {
    pub fn new() -> Inputs {
        let files = repository("/tmp/milo-native-validation-x/signed-grant-private", "http://127.0.0.1:4321");
        let change = change(1, BUN, &files);
        let business = business(&change, &analysis());
        let plan = PlanOutput {
            scenarios: vec![PlannedScenario {
                scenario_id: "answer-after".to_owned(),
                interface: "answer.txt".to_owned(),
                test_method: "Read answer.txt.".to_owned(),
            }],
            notes: "None.".to_owned(),
            ..PlanOutput::default()
        };
        let built = built();
        let evaluation = evaluation(&business, &plan, &built, 1).unwrap();
        let assessed = cruntime::BusinessAssessment {
            probes: vec![EvaluationProbe {
                scenario_id: "answer-after".to_owned(),
                files: vec![EvaluationProbeFile {
                    path: ".milo-evaluation/answer.mjs".to_owned(),
                    content: "process.exit(1)\n".to_owned(),
                }],
                command: vec![BUN.to_owned(), ".milo-evaluation/answer.mjs".to_owned()],
            }],
            ..Default::default()
        };
        Inputs {
            staged_workflow: staged_workflow(&change).unwrap(),
            planning: planning(&business),
            repeated_evaluation: repeated_evaluation(&evaluation, &assessed).unwrap(),
            ui_evaluation: ui_evaluation(&evaluation, BUN),
            review: review(&change, &built).unwrap(),
            ontology: ontology(&change, "native-ontology"),
            change,
            business,
            evaluation,
        }
    }

    pub fn all(&self) -> [(&'static str, &Object); 9] {
        [
            ("complete", &self.change),
            ("workflow", &self.staged_workflow),
            ("business", &self.business),
            ("plan", &self.planning),
            ("evaluate", &self.evaluation),
            ("repeated", &self.repeated_evaluation),
            ("ui", &self.ui_evaluation),
            ("review", &self.review),
            ("ontology", &self.ontology),
        ]
    }
}

/// What a round of work that changed the answer delivered.
fn built() -> Candidate {
    let change =
        Change { path: "answer.txt".to_owned(), content: Some("after".to_owned()), ..Change::new(EEncoding::Utf8) };
    let check = CandidateCheck {
        name: "independent isolation and tree check".to_owned(),
        command: vec![BUN.to_owned(), "check.mjs".to_owned()],
        exit_code: Some(0),
        ..CandidateCheck::new(ProbeReceiptBaseStatus::Passed)
    };
    Candidate { changes: Some(vec![change]), checks: Some(vec![check]), ..Candidate::new(Stage::Change) }
}

fn decoded(input: &Object) -> RuntimeWorkInput {
    cruntime::decode_as("runtimeWorkInput", input.to_json().as_bytes()).unwrap()
}

/// The paths of the files an input's snapshot has.
fn paths(input: &Object) -> Vec<String> {
    decoded(input).snapshot.files.into_iter().map(|file| file.path).collect()
}

#[test]
fn every_input_meets_the_runtime_contract_which_refuses_a_member_it_does_not_know() {
    for (name, input) in Inputs::new().all() {
        let checked = cruntime::check("runtimeWorkInput", &input.into());
        assert!(checked.is_ok(), "{name}: {checked:?}");
        let stranger = input.clone().with("credentialId", "secret-ref");
        assert!(cruntime::check("runtimeWorkInput", &stranger.into()).is_err(), "{name}");
    }
}

#[test]
fn the_other_inputs_leave_the_change_run_as_it_was() {
    let inputs = Inputs::new();
    titled(&inputs.change, "native-cancel");
    let change = decoded(&inputs.change);
    assert_eq!(change.request.unwrap().title, "native-complete");
    assert!(change.analysis.is_absent());
    assert_eq!(change.snapshot.files.len(), 6);
    assert_eq!(change.run.kind, Stage::Change);
}

#[test]
fn the_business_analysis_is_one_a_model_process_may_answer() {
    let candidate = |analysis: Object| {
        cruntime::check("candidate", &obj! { "kind" => "analysis", "analysis" => analysis }.into())
    };
    candidate(analysis()).unwrap();
    assert!(candidate(analysis().with("checkCandidates", arr![])).is_err());
}

#[test]
fn both_ontologies_are_candidates_so_only_the_images_validator_tells_them_apart() {
    for candidate in [sound(), unsound()] {
        cruntime::check("candidate", &candidate.into()).unwrap();
    }
    assert_ne!(sound(), unsound());
}

#[test]
fn the_staged_workflow_is_a_valid_one() {
    let workflow = validate_workflow(&workflow_profile(&Inputs::new().staged_workflow).unwrap()).unwrap();
    let steps: Vec<&str> = workflow.steps.iter().map(|step| step.id.as_str()).collect();
    assert_eq!(steps, ["native-write", "native-check"]);
}

#[test]
fn the_ui_lanes_evaluation_adds_only_the_lane() {
    let inputs = Inputs::new();
    let (plain, ui) = (decoded(&inputs.evaluation), decoded(&inputs.ui_evaluation));
    let factory = ui.run.profile.factory.unwrap();
    assert!(plain.run.profile.factory.is_none());
    assert!(factory.preview.is_some() && factory.hooks.unwrap().after_create.is_some());
    let lane = factory.ui_test.unwrap();
    let accounts = lane.accounts.unwrap();
    assert!(accounts.len() == 1 && accounts.get(UI_ACCOUNT).is_some());
    assert!(lane.login.is_some());

    let mut expected = paths(&inputs.evaluation);
    expected.extend(["app/server.mjs".to_owned(), "scripts/seed.mjs".to_owned()]);
    assert_eq!(paths(&inputs.ui_evaluation), expected);
    assert!(matches!(&ui.run.changes[..], [change] if change.path == "app/server.mjs"));
    assert!(ui.run.changes[0].content.as_ref().unwrap().contains("New order"));
    assert!(!web_app(false, UI_PORT).contains("New order"));
    assert!(ui.evaluation_probes.is_none() && ui.evaluation_ui_tests.is_none());
    // Everything else is the evaluation's.
    assert_eq!((ui.plan, ui.analysis, ui.phase), (plain.plan, plain.analysis, plain.phase));
    assert_eq!(ui.request, plain.request);
}
