//! The planned and evaluated build of a ledger whose balance is to change from `before` to `after` and whose notes are to
//! stay as they are.

use cruntime::{Nullable, RuntimeWorkInput, RuntimeWorkInputAnalysis, RuntimeWorkInputPhase as Phase};
use domain::Stage;
use rt_process::ExitResult;
use serde_json::{Value, json};

use super::app_server::Turn;
use super::json::{plain, typed};
use super::work::{check, digest, file, work};

/// The approved scenarios: the change, and what it must keep.
pub fn scenarios() -> Value {
    let evidence = |path: &str, quote: &str| json!([{"path": path, "digest": digest(quote), "quote": quote}]);
    let balance = evidence("ledger/balance.txt", "before");
    json!([
        {
            "id": "balance-after", "source": "request", "criterion": "The balance reads after.",
            "input": "Read the balance.", "expectedOutcome": "after", "behavior": "changed", "ruleIds": [],
            "handoffIds": [], "checkRefs": ["balance"], "evidence": balance,
            "verification": {
                "source": "supplemented", "kind": "registered_check", "detail": "balance", "evidence": balance,
            },
        },
        {
            "id": "notes-kept", "source": "supplemented", "criterion": "The ledger notes stay as they are.",
            "input": "Read the notes.", "expectedOutcome": "The notes are unchanged.", "behavior": "preserved",
            "ruleIds": [], "handoffIds": [], "checkRefs": [], "evidence": [],
            "verification": {
                "source": "supplemented", "kind": "new_test", "detail": "The file ledger/notes.md",
                "evidence": evidence("ledger/notes.md", "notes"),
            },
        },
    ])
}

/// What the plan fixes for the scenarios, which is also a planner's answer.
pub fn planned() -> Value {
    json!([
        {
            "scenarioId": "balance-after", "interface": "The file ledger/balance.txt holds the balance as plain text.",
            "testMethod": "Read ledger/balance.txt and compare it to after.",
        },
        {
            "scenarioId": "notes-kept", "interface": "The file ledger/notes.md keeps its text.",
            "testMethod": "Read ledger/notes.md and compare it to notes.",
        },
    ])
}

/// An analysis of nothing but the frozen scope with these scenarios.
pub fn scope_of(scenarios: &Value) -> Nullable<RuntimeWorkInputAnalysis> {
    let complete = json!({"status": "complete"});
    typed(json!({
        "kind": "feature", "importance": "low",
        "workScope": {
            "basis": "source", "scenarios": scenarios,
            "coverage": {"contexts": complete, "flows": complete, "handoffs": complete, "rules": complete},
        },
    }))
}

/// The work of one phase. An evaluation's change left the balance as `balance`.
pub fn phase_work(phase: Phase, balance: &str) -> RuntimeWorkInput {
    let registered = check("balance", "exit 0");
    let mut work = work(Stage::Change, std::slice::from_ref(&registered));
    work.phase = Some(phase);
    // A build would run these before Codex; the plan and evaluation phases never do.
    work.run.profile.factory =
        typed(json!({"hooks": {"afterCreate": "touch hook-ran", "beforeRun": "touch hook-ran"}}));
    work.snapshot.files = vec![
        file("ledger/balance.txt", "before"),
        file("ledger/notes.md", "notes"),
        file("ledger/hidden.md", "REPOSITORY-ONLY-TEXT"),
    ];
    work.analysis = scope_of(&scenarios());
    if phase != Phase::Plan {
        work.plan = typed(
            json!({"revision": 2, "scenarios": planned(), "notes": "No dependency is needed.", "createdAt": 1}),
        );
    }
    if phase == Phase::Evaluate {
        work.run.changes = typed(json!([
            {"path": "ledger/balance.txt", "content": balance, "encoding": "utf8", "executable": false},
            {"path": "ledger/extra.md", "content": "CHANGED-ONLY-MARKER", "encoding": "utf8", "executable": false},
        ]));
        work.run.changes.retain(|change| change.content.as_deref() != Some("before"));
        work.run.checks = typed(json!([{
            "name": registered.name, "command": plain(&registered.command), "exitCode": 0, "status": "passed",
            "durationMs": 1, "summary": "Registered check exited with code 0.",
        }]));
    }
    work
}

/// One probe for each scenario, which passes only when the ledger holds what the scenario expects.
pub fn probes() -> Value {
    let probe = |scenario: &str, file: &str, expected: &str| {
        let path = format!(".milo-evaluation/{scenario}.sh");
        let content = format!("[ \"$(cat {file})\" = {expected} ]\n");
        json!({
            "scenarioId": scenario, "files": [{"path": path, "content": content}], "command": ["sh", path],
        })
    };
    json!([probe("balance-after", "ledger/balance.txt", "after"), probe("notes-kept", "ledger/notes.md", "notes"),])
}

/// Writes those probes and answers as their writer.
pub fn write_probes(turn: &Turn) -> Value {
    let probes = probes();
    let written = probes.as_array().unwrap().iter().map(|probe| {
        let file = |field: &str| probe["files"][0][field].as_str().unwrap();
        turn.write(file("path"), file("content"));
        json!({"scenarioId": probe["scenarioId"], "paths": [file("path")], "command": probe["command"]})
    });
    json!({"probes": written.collect::<Value>()})
}

/// The end of a model process that a stall order stopped.
pub fn stalled() -> ExitResult {
    ExitResult { stalled: true, terminated: true, ..ExitResult::default() }
}
