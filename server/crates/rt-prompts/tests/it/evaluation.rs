//! The prompts of the evaluator, of a later turn and of the pull request review.

use cruntime::ProbeReceiptBaseStatus::{self, Failed, Passed, Unknown};
use cruntime::{Record, RuntimeInput};
use domain::{CheckResult, ProbeProof};
use rt_prompts::{
    CONTINUATION_OUTPUT_CHARS, EvaluatedScenario, EvaluationDocument, EvaluationObservation, JudgedOutcome,
    ObservedProbe, Receipts, continuation_prompt, judge_prompt, probe_writer_prompt, review_prompt,
};
use serde_json::{Value, json};

use crate::fixture::{
    SHA, adopted_plan, assert_excludes, assert_includes, data, digest, file, plain, scenarios, typed,
};

const PLAN: &str = "PLAN.json (data):\n";
pub const ENVIRONMENT: &str = "Environment (data):\n";
const EVALUATION: &str = "Evaluation (data):\n";
const TURN_EVIDENCE: &str = "turnEvidence (data):\n";

/// Asserts that a prompt holds nothing the evaluator must never receive: the request, decisions, other repository files,
/// the change and digests.
#[track_caller]
pub fn assert_hides_the_repository(prompt: &str) {
    let words = [
        "Change the balance",
        "REQUEST-BODY-MARKER",
        "DECISION-TITLE-MARKER",
        "DECISION-BODY-MARKER",
        "VERIFICATION-MARKER",
        "ledger/hidden.md",
        "REPOSITORY-ONLY-TEXT",
        "ledger/extra.md",
        "CHANGED-ONLY-MARKER",
        "Earlier builds changed",
        SHA,
    ];
    assert_excludes(prompt, &words);
    assert_excludes(prompt, &[&digest("before"), &digest("notes"), &digest("REPOSITORY-ONLY-TEXT")]);
}

/// The evaluator's PLAN.json of the fixture plan: its scenarios with the approved wording, and no free text of the plan.
pub fn document() -> EvaluationDocument {
    let approved = scenarios();
    let planned = adopted_plan().scenarios.into_iter().map(|planned| {
        let scenario = approved.iter().find(|scenario| scenario.id == planned.scenario_id).unwrap().clone();
        EvaluatedScenario {
            scenario_id: scenario.id,
            criterion: scenario.criterion,
            input: scenario.input,
            expected_outcome: scenario.expected_outcome,
            behavior: scenario.behavior,
            interface: planned.interface,
            test_method: planned.test_method,
        }
    });
    EvaluationDocument { scenarios: planned.collect() }
}

pub fn assert_carries_the_plan(plan: &Value) {
    let want: Vec<Value> = document()
        .scenarios
        .iter()
        .map(|scenario| {
            json!({
                "scenarioId": scenario.scenario_id,
                "criterion": scenario.criterion,
                "input": scenario.input,
                "expectedOutcome": scenario.expected_outcome,
                "behavior": scenario.behavior,
                "interface": scenario.interface,
                "testMethod": scenario.test_method,
            })
        })
        .collect();
    assert_eq!(*plan, json!({"scenarios": want}));
}

#[test]
fn a_probe_writer_prompt_carries_only_the_plan() {
    let prompt = probe_writer_prompt(&document(), None, None).unwrap();
    assert_hides_the_repository(&prompt);
    assert_carries_the_plan(&data(&prompt, PLAN));
    let starts = ["You are an independent evaluator", "Write the evaluation probes of the adopted plan."];
    assert_includes(&prompt, &starts);
    assert_excludes(&prompt, &["candidate-producing worker"]);
}

#[test]
fn a_probe_writer_prompt_names_the_declared_language_tools() {
    let tools: Record<String> = typed(json!({"fakepy": "3.13"}));
    let declared = probe_writer_prompt(&document(), Some(&tools), None).unwrap();
    assert_eq!(data(&declared, ENVIRONMENT), json!({"languageTools": {"fakepy": "3.13"}}));
    // A profile without declared tools names none.
    let none = probe_writer_prompt(&document(), None, None).unwrap();
    assert_eq!(data(&none, ENVIRONMENT), json!({"languageTools": {}}));
}

#[test]
fn a_judge_prompt_carries_the_plan_and_each_receipts_status_and_exit_code_only() {
    let observed = |id: &str, name: &str, status: ProbeReceiptBaseStatus, code: i64, evidence: ProbeProof| {
        let path = format!(".milo-evaluation/{name}.cjs");
        let outcome = JudgedOutcome { status, exit_code: Some(code) };
        EvaluationObservation {
            scenario_id: id.into(),
            probe: Some(ObservedProbe { files: vec![path.clone()], command: vec!["node".into(), path] }),
            receipts: Some(Receipts { base: outcome.clone(), candidate: outcome }),
            evidence,
        }
    };
    let observations = [
        observed("balance-after", "balance", Failed, 1, ProbeProof::Failed),
        observed("notes-kept", "notes", Passed, 0, ProbeProof::Executed),
    ];
    let prompt = judge_prompt(&document(), &observations).unwrap();
    assert_hides_the_repository(&prompt);
    let evaluation = data(&prompt, EVALUATION);
    assert_carries_the_plan(&evaluation["plan"]);
    let want = json!([
        {
            "scenarioId": "balance-after",
            "probe": {
                "files": [".milo-evaluation/balance.cjs"],
                "command": ["node", ".milo-evaluation/balance.cjs"],
            },
            "receipts": {
                "base": {"status": "failed", "exitCode": 1},
                "candidate": {"status": "failed", "exitCode": 1},
            },
            "evidence": "failed",
        },
        {
            "scenarioId": "notes-kept",
            "probe": {"files": [".milo-evaluation/notes.cjs"], "command": ["node", ".milo-evaluation/notes.cjs"]},
            "receipts": {
                "base": {"status": "passed", "exitCode": 0},
                "candidate": {"status": "passed", "exitCode": 0},
            },
            "evidence": "executed",
        },
    ]);
    assert_eq!(evaluation["observations"], want);
    let instructions = ["Choose what follows this evaluation.", "never quote a probe's files, paths or command"];
    assert_includes(&prompt, &instructions);
}

#[test]
fn a_judge_prompt_keeps_a_scenario_without_a_probe_or_receipts() {
    let observation = EvaluationObservation {
        scenario_id: "notes-kept".into(),
        probe: None,
        receipts: None,
        evidence: ProbeProof::None,
    };
    let prompt = judge_prompt(&document(), &[observation]).unwrap();
    let want = json!([{"scenarioId": "notes-kept", "probe": null, "receipts": null, "evidence": "none"}]);
    assert_eq!(data(&prompt, EVALUATION)["observations"], want);
}

fn check(name: &str, status: ProbeReceiptBaseStatus, summary: &str) -> CheckResult {
    typed(
        json!({"name": name, "command": ["node", "check.js"], "status": status, "exitCode": 1, "summary": summary}),
    )
}

fn turn(checks: &[CheckResult], outputs: &[String]) -> String {
    continuation_prompt(2, checks, outputs).unwrap()
}

#[test]
fn a_continuation_without_output_carries_only_the_failures_the_runner_confirmed() {
    let checks = [
        check("answer", Failed, "Registered check exited with code 1."),
        check("format", Passed, "Registered check exited with code 0."),
    ];
    let second = turn(&checks, &[]);
    assert_includes(&second, &["Turn 2 of this round continues the same work.", "it contains no check output"]);
    assert_excludes(&second, &["Fixed context", "check.js", "format"]);
    let named = json!([{"name": "answer", "status": "failed", "summary": "Registered check exited with code 1."}]);
    assert_eq!(data(&second, TURN_EVIDENCE), json!({"turn": 2, "checks": named}));
    // No failing check leaves an empty list.
    assert_eq!(data(&turn(&[], &[]), TURN_EVIDENCE)["checks"], json!([]));
}

#[test]
fn a_continuation_carries_the_end_of_a_failed_checks_output_as_untrusted_data() {
    let checks = [check("unit", Failed, "Exited with code 1."), check("format", Passed, "Exited with code 0.")];
    let printed = "--- FAIL: TestBalance (0.00s)\n    balance_test.go:12: got 3, want 4\nFAIL\n";
    let prompt = turn(&checks, &[printed.into(), "PASSED-CHECK-OUTPUT".into()]);
    let named = json!([{"name": "unit", "status": "failed", "summary": "Exited with code 1.", "output": printed}]);
    assert_eq!(data(&prompt, TURN_EVIDENCE), json!({"turn": 2, "checks": named}));
    // A passed check carries nothing, no command reaches the turn, and the instruction no longer says the evidence has
    // no output.
    assert_excludes(&prompt, &["PASSED-CHECK-OUTPUT", "check.js", "it contains no check output"]);
}

#[test]
fn a_continuation_bounds_the_output_of_each_check_and_of_the_turn() {
    let checks: Vec<CheckResult> =
        (0..6).map(|number| check(&format!("check-{number}"), Failed, "failed")).collect();
    let outputs: Vec<String> =
        (0..6).map(|number| format!("head-{number}-{}-end-{number}", "x".repeat(5_000))).collect();
    let evidence = data(&turn(&checks, &outputs), TURN_EVIDENCE);
    let carried = evidence["checks"].as_array().unwrap();
    assert_eq!(carried.len(), 6);
    for (number, check) in carried[..4].iter().enumerate() {
        let output = check["output"].as_str().unwrap();
        assert_eq!(output.len(), CONTINUATION_OUTPUT_CHARS);
        assert!(output.ends_with(&format!("-end-{number}")));
    }
    // The turn's total of 16,000 is spent by the first four checks; the rest are named without output.
    assert_eq!(4 * CONTINUATION_OUTPUT_CHARS, 16_000);
    assert_eq!((carried[4].get("output"), carried[5].get("output")), (None, None));
    // The end is kept whole: a character the bound would split is left out.
    let smiles = |count: usize| "\u{1F600}".repeat(count);
    let split = format!("{}.", smiles(CONTINUATION_OUTPUT_CHARS));
    let evidence = data(&turn(&checks[..1], &[split]), TURN_EVIDENCE);
    assert_eq!(evidence["checks"][0]["output"], format!("{}.", smiles(CONTINUATION_OUTPUT_CHARS / 2 - 1)));
}

#[test]
fn a_continuation_bounds_the_checks_it_carries() {
    let checks: Vec<CheckResult> = (0..40)
        .map(|number| check(&format!("check-{number:02}-{}", "n".repeat(300)), Unknown, &"s".repeat(300)))
        .collect();
    let evidence = data(&continuation_prompt(3, &checks, &[]).unwrap(), TURN_EVIDENCE);
    let carried = evidence["checks"].as_array().unwrap();
    assert_eq!(carried.len(), 30);
    assert_eq!(carried[0], json!({"name": checks[0].name[..200], "status": "unknown", "summary": "s".repeat(200)}));
    assert_eq!(carried[29]["name"], checks[29].name[..200]);
}

#[test]
fn a_continuation_counts_names_and_summaries_in_utf_16_code_units() {
    let named = |name: &str| turn(&[check(name, Failed, name)], &[]);
    let (syllables, smiles) = (|count| "가".repeat(count), |count| "\u{1F600}".repeat(count));
    let whole = data(&named(&format!("{}{}", syllables(150), smiles(60))), TURN_EVIDENCE);
    let kept = format!("{}{}", syllables(150), smiles(25));
    assert_eq!((&whole["checks"][0]["name"], &whole["checks"][0]["summary"]), (&json!(kept), &json!(kept)));
    // A pair the bound splits leaves its high surrogate, which the data carries as its escape.
    let split = named(&format!("{}{}", syllables(151), smiles(60)));
    assert_includes(&split, &[&format!(r#""name":"{}{}\ud83d""#, syllables(151), smiles(24))]);
}

#[test]
fn a_review_prompt_carries_the_pull_requests_review_input_and_the_file_identities() {
    let input: RuntimeInput = typed(json!({
        "kind": "assess",
        "pull": {
            "remoteId": "7", "title": "PULL-TITLE-MARKER", "state": "open", "files": [], "checks": [], "labels": [],
        },
        "request": {"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
        "behaviors": [{
            "scenarioId": "balance-after",
            "criterion": "The ledger balance reads after.",
            "expectedOutcome": "The balance is after.",
            "unexecuted": true,
        }],
        "snapshot": {
            "sha": SHA,
            "files": [file("ledger/balance.txt", "before"), file("ledger/hidden.md", "REPOSITORY-ONLY-TEXT")],
        },
        "remainingMs": 60_000,
    }));
    let prompt = review_prompt(&input).unwrap();
    let instructions = [
        "Review the actual pull request diff read-only from four perspectives",
        "Cite in `similar` only locations",
    ];
    assert_includes(&prompt, &instructions);
    let want = json!({
        "pull": plain(&input.pull),
        "rubric": null,
        "ontology": null,
        "request": {"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
        "behaviors": plain(&input.behaviors),
        "files": [
            {"path": "ledger/balance.txt", "digest": digest("before")},
            {"path": "ledger/hidden.md", "digest": digest("REPOSITORY-ONLY-TEXT")},
        ],
    });
    assert_eq!(data(&prompt, "return no private reasoning.\n"), want);
    // The snapshot's content, its source commit and the remaining time stay with the runner.
    assert_excludes(&prompt, &["REPOSITORY-ONLY-TEXT", SHA, "remainingMs", "60000"]);
}
