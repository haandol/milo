use cruntime::{
    Evidence, Limits, ProbeReceiptBaseStatus, WorkflowEntry, WorkflowHandoff, WorkflowReferences,
    WorkflowReferencesBaseline, WorkflowReferencesDecision, WorkflowReferencesOntology,
};
use domain::*;
use jsjson::Value;

use crate::support::{check, passed_results, texts, unit_check};

const STAGES: [Stage; 5] = [Stage::Baseline, Stage::Ontology, Stage::Analysis, Stage::Decision, Stage::Change];

const LIMITS: Limits = Limits { active_ms: 240 * 60 * 1000, rounds: 20, tokens: None };

fn profile(
    stages: &[Stage],
    checks: &[DevelopmentCheck],
    workflow: Option<&WorkflowDefinition>,
) -> WorkflowProfile {
    WorkflowProfile {
        stages: stages.to_vec(),
        checks: checks.to_vec(),
        limits: LIMITS,
        workflow: workflow.map(|workflow| jsjson::to_value(workflow).unwrap()),
    }
}

fn validated(
    stages: &[Stage],
    checks: &[DevelopmentCheck],
    workflow: &WorkflowDefinition,
) -> base::Result<WorkflowDefinition> {
    validate_workflow(&profile(stages, checks, Some(workflow)))
}

fn change_step(workflow: &mut WorkflowDefinition) -> &mut WorkflowStep {
    workflow.steps.iter_mut().find(|step| step.stage == Stage::Change).unwrap()
}

fn handoff(from: &str, to: &str, artifacts: &[String]) -> WorkflowHandoff {
    WorkflowHandoff { from: from.to_owned(), to: to.to_owned(), artifacts: artifacts.to_vec() }
}

/// A change workflow that forks into `checked` and `alternative` and joins again in `finish`. Only `checked` runs the
/// checks unless both do.
fn forked(checks: &[DevelopmentCheck], both_checked: bool) -> WorkflowDefinition {
    let template = default_workflow(&[Stage::Change], checks).steps.remove(0);
    let inputs = |more: &[&str]| [template.inputs.clone(), texts(more)].concat();
    let prepare = WorkflowStep {
        id: "prepare".to_owned(),
        responsibility: "고정한 범위를 두 허용 작업 경로에 전달한다.".to_owned(),
        outputs: texts(&["work_scope"]),
        required_checks: Vec::new(),
        ..template.clone()
    };
    let branches = ["checked", "alternative"].map(|id| WorkflowStep {
        id: id.to_owned(),
        inputs: inputs(&["work_scope"]),
        outputs: texts(&["change_candidate", "change_scope"]),
        required_checks: if id == "checked" || both_checked { checks.to_vec() } else { Vec::new() },
        ..template.clone()
    });
    let finish = WorkflowStep {
        id: "finish".to_owned(),
        responsibility: "인계받은 같은 변경의 검사 결과와 범위 결과를 반환한다.".to_owned(),
        inputs: inputs(&["change_candidate", "change_scope"]),
        outputs: texts(&["development_check_results"]),
        required_checks: Vec::new(),
        ..template.clone()
    };
    let handoffs = branches.iter().flat_map(|branch| {
        [handoff("prepare", &branch.id, &branch.inputs), handoff(&branch.id, "finish", &finish.inputs)]
    });
    WorkflowDefinition {
        entries: vec![WorkflowEntry { stage: Stage::Change, step_id: "prepare".to_owned() }],
        handoffs: handoffs.collect(),
        steps: [vec![prepare], branches.to_vec(), vec![finish]].concat(),
        references: None,
    }
}

/// What the controller observes of the path over `checked`, every check passing.
fn observed_path(workflow: &WorkflowDefinition) -> Vec<WorkflowObservation> {
    ["prepare", "checked", "finish"]
        .map(|id| {
            let step = workflow.steps.iter().find(|step| step.id == id).unwrap();
            WorkflowObservation {
                step_id: id.to_owned(),
                inputs: step.inputs.clone(),
                outputs: step.outputs.clone(),
                checks: passed_results(&step.required_checks),
                ..Default::default()
            }
        })
        .to_vec()
}

fn refusal(result: base::Result<impl std::fmt::Debug>) -> Code {
    code_of(&result.unwrap_err())
}

#[test]
fn the_built_in_workflow_is_valid_and_requires_the_registered_checks() {
    let registered = DevelopmentCheck { timeout_ms: Some(5_000), ..unit_check() };
    let mut workflow = default_workflow(&STAGES, &[registered]);
    cruntime::check("workflow", &jsjson::to_value(&workflow).unwrap()).unwrap();
    assert_eq!(validated(&STAGES, &[unit_check()], &workflow).unwrap(), workflow);
    assert_eq!(change_step(&mut workflow).required_checks, [unit_check()]);
}

#[test]
fn an_explicit_fork_is_accepted_as_it_is() {
    let workflow = forked(&[unit_check()], true);
    assert_eq!(validated(&[Stage::Change], &[unit_check()], &workflow).unwrap(), workflow);
}

#[test]
fn a_profile_without_a_workflow_uses_the_built_in_one() {
    let checks = [check("lint", &["node", "lint.js"])];
    assert_eq!(validate_workflow(&profile(&STAGES, &checks, None)).unwrap(), default_workflow(&STAGES, &checks));
}

#[test]
fn a_workflow_that_breaks_its_stage_contract_is_refused() {
    type Break = Box<dyn Fn(&mut WorkflowDefinition)>;
    let step =
        |change: fn(&mut WorkflowStep)| -> Break { Box::new(move |workflow| change(&mut workflow.steps[0])) };
    let mut violations: Vec<(String, Break)> = [
        ("a missing purpose", step(|step| step.purpose = " ".to_owned())),
        ("a missing responsibility", step(|step| step.responsibility = String::new())),
        ("missing fixed source input", step(|step| step.inputs.retain(|id| id != "fixed_source"))),
        ("missing change output", step(|step| step.outputs.retain(|id| id != "change_candidate"))),
        ("forged approval input", step(|step| step.outputs.push("decision_approvals".to_owned()))),
        ("a candidate from another task kind", step(|step| step.outputs.push("decision_candidate".to_owned()))),
        ("what comes with another task kind's candidate", step(|step| step.outputs.push("coverage".to_owned()))),
        ("a missing registered check", step(|step| step.required_checks.clear())),
        (
            "another command under the registered name",
            step(|step| step.required_checks[0].command = texts(&["true"])),
        ),
        ("an unregistered check", step(|step| step.required_checks.push(check("claimed", &["true"])))),
        ("an undeclared context reference", step(|step| step.context_ids = texts(&["unconfirmed-context"]))),
        ("an undeclared rule reference", step(|step| step.rule_ids = texts(&["unconfirmed-rule"]))),
        ("an undeclared decision reference", step(|step| step.decision_ids = texts(&["unreviewed-decision"]))),
        ("an undeclared contract reference", step(|step| step.adr_paths = texts(&["unconfirmed-contract.md"]))),
        ("a repeated input", step(|step| step.inputs.push("fixed_source".to_owned()))),
        ("an input beyond the entry's contract", step(|step| step.inputs.push("fixed_review".to_owned()))),
    ]
    .map(|(name, change)| (name.to_owned(), change))
    .into();
    violations.push((
        "an empty explicit workflow".to_owned(),
        Box::new(|workflow| {
            workflow.steps.clear();
            workflow.entries.clear();
        }),
    ));
    violations.push((
        "a dangling handoff".to_owned(),
        Box::new(|workflow| workflow.handoffs.push(handoff("change", "missing", &texts(&["change_candidate"])))),
    ));
    let template = default_workflow(&[Stage::Change], &[]).steps.remove(0);
    for condition in template.preconditions {
        violations.push((
            format!("missing {condition}"),
            Box::new(move |workflow| workflow.steps[0].preconditions.retain(|entry| *entry != condition)),
        ));
    }
    for rule in template.stop_rules {
        violations.push((
            format!("missing stop on {rule}"),
            Box::new(move |workflow| workflow.steps[0].stop_rules.retain(|entry| *entry != rule)),
        ));
    }
    for (name, change) in violations {
        let mut workflow = default_workflow(&[Stage::Change], &[unit_check()]);
        change(&mut workflow);
        assert!(validated(&[Stage::Change], &[unit_check()], &workflow).is_err(), "{name} was accepted");
    }
}

#[test]
fn a_path_that_breaks_the_graph_is_refused() {
    let checks = [unit_check()];
    let refused = |workflow: &WorkflowDefinition| {
        assert_eq!(refusal(validated(&[Stage::Change], &checks, workflow)), Code::InvalidInput);
    };
    // One branch reaches the end without the checks.
    refused(&forked(&checks, false));

    let mut without_input = forked(&checks, true);
    without_input.handoffs[0].artifacts = texts(&["work_scope"]);
    refused(&without_input);

    let mut cycle = forked(&checks, true);
    let artifacts = cycle.steps[1].inputs.clone();
    cycle.handoffs.push(handoff("checked", "checked", &artifacts));
    refused(&cycle);

    let mut changed_after_checks = forked(&checks, true);
    changed_after_checks.steps[3].outputs.push("change_candidate".to_owned());
    refused(&changed_after_checks);

    let mut repeated = forked(&checks, true);
    repeated.handoffs.push(repeated.handoffs[0].clone());
    refused(&repeated);

    let mut unreached = forked(&checks, true);
    unreached.handoffs.retain(|edge| edge.to != "alternative");
    refused(&unreached);

    let mut twice = forked(&checks, true);
    twice.steps[2].id = "checked".to_owned();
    refused(&twice);
}

#[test]
fn a_handoff_that_leaves_the_change_out_leaves_its_checks_out() {
    let checks = [unit_check()];
    let mut workflow = forked(&checks, true);
    // The last step makes its change anew, so what the branches checked says nothing about it.
    let finish = &mut workflow.steps[3];
    finish.inputs.retain(|artifact| artifact != "change_candidate");
    finish.outputs.push("change_candidate".to_owned());
    let artifacts = finish.inputs.clone();
    for edge in workflow.handoffs.iter_mut().filter(|edge| edge.to == "finish") {
        edge.artifacts = artifacts.clone();
    }
    assert_eq!(refusal(validated(&[Stage::Change], &checks, &workflow)), Code::InvalidInput);
    workflow.steps[3].required_checks = checks.to_vec();
    assert_eq!(validated(&[Stage::Change], &checks, &workflow).unwrap(), workflow);
}

#[test]
fn every_registered_occurrence_is_required() {
    let checks = [unit_check(), check("test", &["node", "--test", "integration.js"]), unit_check()];
    let mut workflow = default_workflow(&[Stage::Change], &checks);
    assert_eq!(validated(&[Stage::Change], &checks, &workflow).unwrap(), workflow);
    workflow.steps[0].required_checks.pop();
    assert_eq!(refusal(validated(&[Stage::Change], &checks, &workflow)), Code::InvalidInput);
}

#[test]
fn an_explicit_workflow_that_drops_the_registered_checks_is_refused() {
    let mut workflow = default_workflow(&STAGES, &[unit_check()]);
    change_step(&mut workflow).required_checks.clear();
    assert_eq!(refusal(validated(&STAGES, &[unit_check()], &workflow)), Code::InvalidInput);
}

fn referenced() -> WorkflowDefinition {
    let mut workflow = default_workflow(&STAGES, &[unit_check()]);
    workflow.references = Some(WorkflowReferences {
        baseline: WorkflowReferencesBaseline {
            id: "baseline-1".to_owned(),
            revision: 1,
            source_sha: "a1b2c3".to_owned(),
        },
        ontology: Some(WorkflowReferencesOntology { id: "ontology-1".to_owned(), revision: 2 }),
        context_ids: texts(&["orders"]),
        rule_ids: texts(&["orders-read"]),
        adrs: vec![Evidence {
            path: "docs/adr/orders.md".to_owned(),
            digest: "digest".to_owned(),
            quote: "Only authorized users may read orders.".to_owned(),
        }],
        decisions: Vec::new(),
    });
    let change = change_step(&mut workflow);
    change.adr_paths = texts(&["docs/adr/orders.md"]);
    change.context_ids = texts(&["orders"]);
    change.rule_ids = texts(&["orders-read"]);
    workflow
}

#[test]
fn declared_references_are_accepted() {
    let workflow = referenced();
    assert_eq!(validated(&STAGES, &[unit_check()], &workflow).unwrap(), workflow);
}

#[test]
fn a_reference_without_its_model_or_declared_twice_is_refused() {
    let breaks: [fn(&mut WorkflowReferences); 4] = [
        |references| references.ontology = None,
        |references| references.context_ids.push("orders".to_owned()),
        |references| references.adrs.push(references.adrs[0].clone()),
        |references| {
            let decision = WorkflowReferencesDecision { id: "decision-1".to_owned(), ..Default::default() };
            references.decisions = vec![decision.clone(), decision];
        },
    ];
    for change in breaks {
        let mut workflow = referenced();
        change(workflow.references.as_mut().unwrap());
        assert!(validated(&STAGES, &[unit_check()], &workflow).is_err());
    }
}

#[test]
fn a_malformed_profile_is_a_contract_failure_and_no_public_one() {
    let checks = [unit_check()];
    let mut absolute = default_workflow(&[Stage::Change], &checks);
    absolute.steps[0].adr_paths = texts(&["/etc/contract.md"]);
    let explicit =
        |workflow: Value| WorkflowProfile { workflow: Some(workflow), ..profile(&[Stage::Change], &checks, None) };
    let cases = [
        ("a check without command", profile(&[Stage::Change], &[check("test", &[])], None)),
        ("a null workflow", explicit(Value::Null)),
        (
            "an unknown workflow key",
            explicit(jsjson::parse(r#"{"entries":[],"steps":[],"handoffs":[],"extra":1}"#).unwrap()),
        ),
        (
            "limits without rounds",
            WorkflowProfile {
                limits: Limits { active_ms: 1, ..Default::default() },
                ..profile(&[Stage::Change], &checks, None)
            },
        ),
        ("an absolute contract path", profile(&[Stage::Change], &checks, Some(&absolute))),
    ];
    for (name, profile) in cases {
        let error = validate_workflow(&profile).unwrap_err();
        assert!(error.has::<MalformedProfile>() && !error.has::<Failure>(), "{name}: {error}");
    }
    let duplicated = profile(&[Stage::Change, Stage::Change], &checks, None);
    assert_eq!(refusal(validate_workflow(&duplicated)), Code::InvalidInput);
}

#[test]
fn a_contract_path_stays_inside_the_repository() {
    for path in ["../a.md", "a/./b.md", "a//b.md", "docs\\a.md", "a\nb.md", "docs/"] {
        let mut workflow = referenced();
        change_step(&mut workflow).adr_paths = texts(&[path]);
        workflow.references.as_mut().unwrap().adrs[0].path = path.to_owned();
        assert!(validated(&STAGES, &[unit_check()], &workflow).unwrap_err().has::<MalformedProfile>(), "{path:?}");
    }
}

#[test]
fn dispatch_offers_the_entry_and_the_declared_successors() {
    let checks = [unit_check()];
    let workflow = forked(&checks, true);
    let profile = profile(&[Stage::Change], &checks, Some(&workflow));
    let observations = observed_path(&workflow);
    let offered = |completed: &[WorkflowObservation]| -> Vec<String> {
        let next = workflow_dispatch(&profile, Stage::Change, completed).unwrap();
        next.into_iter().map(|step| step.id).collect()
    };
    assert_eq!(offered(&[]), ["prepare"]);
    assert_eq!(offered(&observations[..1]), ["checked", "alternative"]);
    assert_eq!(offered(&observations[..2]), ["finish"]);
    assert!(offered(&observations).is_empty());

    let execution = |completed| validate_workflow_execution(&profile, Stage::Change, completed);
    assert_eq!(refusal(execution(&[])), Code::NotReady);
    assert_eq!(refusal(execution(&observations[..2])), Code::NotReady, "it has not reached a terminal step");
    execution(&observations).unwrap();
    assert_eq!(refusal(workflow_dispatch(&profile, Stage::Baseline, &[])), Code::NotReady, "it has no entry");
}

#[test]
fn a_wrong_observation_ends_dispatch_and_completion() {
    let checks = [unit_check()];
    let workflow = forked(&checks, true);
    let profile = profile(&[Stage::Change], &checks, Some(&workflow));
    let cases: [(&str, Code, fn(&mut Vec<WorkflowObservation>)); 13] = [
        ("skipped entry", Code::Conflict, |path| drop(path.remove(0))),
        ("undeclared transition", Code::Conflict, |path| drop(path.remove(1))),
        ("repeated step", Code::Conflict, |path| path.insert(2, path[1].clone())),
        ("missing input", Code::NotReady, |path| path[1].inputs.retain(|id| id != "work_scope")),
        ("missing output", Code::NotReady, |path| path[0].outputs.clear()),
        ("an input named twice", Code::InvalidInput, |path| path[1].inputs.push("work_scope".to_owned())),
        ("another stage's candidate", Code::NotReady, |path| path[0].outputs.push("analysis".to_owned())),
        ("missing check", Code::NotReady, |path| path[1].checks.clear()),
        ("failed check", Code::NotReady, |path| {
            path[1].checks[0].status = ProbeReceiptBaseStatus::Failed;
            path[1].checks[0].exit_code = Some(1);
        }),
        ("unknown check", Code::NotReady, |path| {
            path[1].checks[0].status = ProbeReceiptBaseStatus::Unknown;
            path[1].checks[0].exit_code = None;
        }),
        ("different command", Code::NotReady, |path| path[1].checks[0].command = texts(&["true"])),
        ("a check no step required", Code::NotReady, |path| path[0].checks = passed_results(&[unit_check()])),
        ("another change after checks", Code::NotReady, |path| path[2].outputs.push("change_candidate".to_owned())),
    ];
    for (name, code, change) in cases {
        let mut observations = observed_path(&workflow);
        change(&mut observations);
        assert_eq!(refusal(workflow_dispatch(&profile, Stage::Change, &observations)), code, "{name}");
        assert_eq!(refusal(validate_workflow_execution(&profile, Stage::Change, &observations)), code, "{name}");
    }
}

#[test]
fn a_path_that_checks_twice_counts_its_latest_results() {
    let checks = [unit_check()];
    let mut workflow = forked(&checks, true);
    workflow.steps[3].required_checks = checks.to_vec();
    let profile = profile(&[Stage::Change], &checks, Some(&workflow));
    validate_workflow_execution(&profile, Stage::Change, &observed_path(&workflow)).unwrap();
}

#[test]
fn a_bootstrap_change_completes_on_its_observed_path() {
    let profile = profile(&STAGES, &[], Some(&default_workflow(&STAGES, &[])));
    let step = workflow_dispatch(&profile, Stage::Change, &[]).unwrap().remove(0);
    let observed =
        WorkflowObservation { step_id: step.id, inputs: step.inputs, outputs: step.outputs, ..Default::default() };
    let execution =
        |completed: Vec<WorkflowObservation>| validate_workflow_execution(&profile, Stage::Change, &completed);
    execution(vec![observed.clone()]).unwrap();
    let unregistered =
        WorkflowObservation { checks: passed_results(&[check("unregistered", &["true"])]), ..observed };
    assert_eq!(refusal(execution(vec![unregistered])), Code::NotReady);
    assert_eq!(refusal(execution(vec![])), Code::NotReady);
}
