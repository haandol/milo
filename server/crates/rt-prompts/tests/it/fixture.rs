//! A task of each kind with a request, a decision, a fixed snapshot and a frozen scope, and the comparisons the tests
//! make with the data a prompt carries.

use cruntime::{
    BusinessScenario, EvaluationPlan, EvaluationProbe, Nullable, RuntimeReviewEvidenceSessionProfileStage as Kind,
    RuntimeSnapshotFile, RuntimeWorkInput, RuntimeWorkInputPhase, RuntimeWorkInputRepairEvidence,
};
use rt_prompts::{WorkOptions, plan_prompt, work_prompt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const FIXED_CONTEXT: &str = "Fixed context (data):\n";
pub const PLAN_INPUT: &str = "Plan input (data):\n";
pub const DISPATCHED: &str = "Dispatched workflow step and delivered artifacts (data):\n";

pub const SHA: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

pub fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

pub fn typed<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("the fixture has the type's shape")
}

/// A value as JSON carries it.
pub fn plain<T: Serialize + ?Sized>(value: &T) -> Value {
    let text = jsjson::encode(value).expect("the value has a JSON form");
    serde_json::from_str(&text).expect("what was written is JSON")
}

pub fn file(path: &str, content: &str) -> RuntimeSnapshotFile {
    typed(json!({"path": path, "content": content, "digest": digest(content), "encoding": "utf8", "kind": "text"}))
}

pub fn balance_check() -> Value {
    json!({"name": "balance", "command": ["node", "scripts/check-balance.js"]})
}

/// The approved scenarios of the frozen scope: one stated by the request that changes a behavior, one the analysis
/// supplemented that preserves one.
pub fn scenarios() -> Vec<BusinessScenario> {
    let evidence = json!([{"path": "ledger/balance.txt", "digest": digest("before"), "quote": "before"}]);
    typed(json!([
        {
            "id": "balance-after",
            "source": "request",
            "criterion": "The ledger balance reads after.",
            "input": "Read the balance.",
            "expectedOutcome": "The balance is after.",
            "behavior": "changed",
            "ruleIds": [],
            "handoffIds": [],
            "checkRefs": ["balance"],
            "evidence": evidence,
            "verification": {
                "source": "supplemented", "kind": "registered_check", "detail": "balance", "evidence": evidence,
            },
        },
        {
            "id": "notes-kept",
            "source": "supplemented",
            "criterion": "The ledger notes stay as they are.",
            "input": "Read the notes.",
            "expectedOutcome": "The notes are unchanged.",
            "behavior": "preserved",
            "ruleIds": [],
            "handoffIds": [],
            "checkRefs": [],
            "evidence": [],
            "verification": {
                "source": "supplemented",
                "kind": "new_test",
                "detail": "The file ledger/notes.md",
                "evidence": [{"path": "ledger/notes.md", "digest": digest("notes"), "quote": "notes"}],
            },
        },
    ]))
}

pub fn adopted_plan() -> EvaluationPlan {
    typed(json!({
        "revision": 2,
        "scenarios": [
            {
                "scenarioId": "balance-after",
                "interface": "The file ledger/balance.txt holds the balance as plain text.",
                "testMethod": "Read ledger/balance.txt with node:fs and compare it to after.",
            },
            {
                "scenarioId": "notes-kept",
                "interface": "The file ledger/notes.md keeps its text.",
                "testMethod": "Read ledger/notes.md with node:fs and compare it to notes.",
            },
        ],
        "notes": "Both scenarios read plain files; no dependency is needed.",
        "createdAt": 1,
    }))
}

/// A fixed evaluation probe: what no build, plan or prompt that does not evaluate may ever carry.
pub fn probe() -> EvaluationProbe {
    let content =
        r#"process.exit(require("node:fs").readFileSync("ledger/balance.txt", "utf8") === "after" ? 0 : 1)"#;
    typed(json!({
        "scenarioId": "balance-after",
        "files": [{"path": ".milo-evaluation/balance.cjs", "content": content}],
        "command": ["node", ".milo-evaluation/balance.cjs"],
    }))
}

pub fn work(kind: Kind) -> RuntimeWorkInput {
    let complete = json!({"status": "complete"});
    typed(json!({
        "run": {
            "id": "work",
            "kind": kind,
            "status": "running",
            "changes": [],
            "profile": {
                "id": "profile",
                "name": "Phases",
                "checks": [balance_check()],
                "requiredCi": [],
                "harnessInstructions": "FIXED-HARNESS-MARKER",
                "stages": [kind],
            },
        },
        "project": {"id": "project", "name": "Phases", "status": "active", "ontologyEnabled": false},
        "snapshot": {
            "sha": SHA,
            "complete": true,
            "files": [
                file("ledger/balance.txt", "before"),
                file("ledger/notes.md", "notes"),
                file("ledger/hidden.md", "REPOSITORY-ONLY-TEXT"),
            ],
        },
        "request": {"title": "Change the balance", "body": "REQUEST-BODY-MARKER"},
        "analysis": {
            "kind": "bug",
            "importance": "low",
            "workScope": {
                "basis": "source",
                "coverage": {"contexts": complete, "flows": complete, "handoffs": complete, "rules": complete},
                "scenarios": scenarios(),
            },
        },
        "decisions": [{
            "title": "DECISION-TITLE-MARKER",
            "body": "DECISION-BODY-MARKER",
            "verification": ["VERIFICATION-MARKER"],
        }],
    }))
}

/// A change in its plan phase.
pub fn planning() -> RuntimeWorkInput {
    RuntimeWorkInput { phase: Some(RuntimeWorkInputPhase::Plan), ..work(Kind::Change) }
}

/// A change in its plan phase that revises the adopted plan.
pub fn replanning() -> RuntimeWorkInput {
    RuntimeWorkInput { plan: Nullable::Value(adopted_plan()), ..planning() }
}

/// A change that builds the adopted plan.
pub fn building() -> RuntimeWorkInput {
    RuntimeWorkInput {
        phase: Some(RuntimeWorkInputPhase::Build),
        plan: Nullable::Value(adopted_plan()),
        ..work(Kind::Change)
    }
}

pub fn repair_evidence(output: &str) -> RuntimeWorkInputRepairEvidence {
    let scenario = &scenarios()[0];
    typed(json!({
        "round": 1,
        "checks": [],
        "reasons": ["평가 프로브가 시나리오를 증명하지 못했습니다."],
        "scenarios": [{
            "id": scenario.id,
            "status": "failed",
            "input": scenario.input,
            "expectedOutcome": scenario.expected_outcome,
            "probe": {"base": "failed", "candidate": "failed", "output": output},
        }],
    }))
}

/// The work prompt without a workflow step.
pub fn work_text(input: &RuntimeWorkInput) -> String {
    work_prompt(input, &WorkOptions::default()).expect("a work prompt")
}

pub fn plan_text(input: &RuntimeWorkInput) -> String {
    plan_prompt(input).expect("a plan prompt")
}

/// The fixed context a work prompt without a workflow step carries.
pub fn context(input: &RuntimeWorkInput) -> Value {
    data(&work_text(input), FIXED_CONTEXT)
}

/// The JSON value a prompt carries on the line after its marker.
pub fn data(prompt: &str, marker: &str) -> Value {
    let (_, after) = prompt.rsplit_once(marker).unwrap_or_else(|| panic!("the prompt has no {marker:?}"));
    let line = after.lines().next().unwrap_or_default();
    serde_json::from_str(line).unwrap_or_else(|error| panic!("the data after {marker:?} is not JSON: {error}"))
}

/// Asserts that every member of `want` has an equal value in `got`, recursively for objects.
#[track_caller]
pub fn assert_matches(got: &Value, want: &Value) {
    assert!(matches(got, want), "got {got}\nwant a match of {want}");
}

fn matches(got: &Value, want: &Value) -> bool {
    let (Value::Object(got), Value::Object(want)) = (got, want) else { return got == want };
    want.iter().all(|(name, member)| got.get(name).is_some_and(|actual| matches(actual, member)))
}

#[track_caller]
pub fn assert_includes(prompt: &str, texts: &[&str]) {
    for text in texts {
        assert!(prompt.contains(text), "the prompt does not contain {text:?}");
    }
}

#[track_caller]
pub fn assert_excludes(prompt: &str, texts: &[&str]) {
    for text in texts {
        assert!(!prompt.contains(text), "the prompt contains {text:?}");
    }
}
