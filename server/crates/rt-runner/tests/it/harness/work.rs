//! The work the tests carry, on a repository whose `answer.txt` holds `before` and is to hold `after`; and the answers a
//! model gives to it.

use cruntime::{
    Check, Kind, RuntimeInput, RuntimeSnapshotFile, RuntimeWorkInput, RuntimeWorkInputRunAttempt, RuntimeWorkResult,
};
use domain::Stage;
use rt_process::ExitResult;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::app_server::Turn;
use super::json::{plain, typed};

pub const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// What is left of every fixture work: more than a round takes on a busy machine.
pub const REMAINING_MS: f64 = 600_000.0;

/// The harness instructions and the request of every fixture work.
pub const INSTRUCTIONS: &str = "FIXED-HARNESS-MARKER";
pub const REQUEST_TITLE: &str = "REQUEST-TITLE-MARKER";

pub fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text))
}

pub fn file(path: &str, content: &str) -> RuntimeSnapshotFile {
    typed(json!({
        "path": path, "content": content, "digest": digest(content), "encoding": "utf8", "kind": "text", "mode": "100644",
        "reason": null,
    }))
}

/// A registered check that runs a shell script.
pub fn check(name: &str, script: &str) -> Check {
    Check { name: name.to_owned(), command: ["sh", "-c", script].map(Into::into).into(), ..Check::default() }
}

/// Passes only once the answer is `after`.
pub fn answer_check() -> Check {
    check("actual answer", r#"[ "$(cat answer.txt)" = after ]"#)
}

/// The assessment of a pull request that proposes the fixture's repository.
pub fn assessment() -> RuntimeInput {
    RuntimeInput {
        snapshot: Some(work(Stage::Change, &[]).snapshot),
        remaining_ms: Some(REMAINING_MS),
        pull: typed(json!({
            "remoteId": "1", "url": "https://example.test/pull/1", "branch": "topic", "baseBranch": "main",
            "headSha": SHA, "baseSha": digest("base")[..40], "state": "open", "draft": false, "title": "Docs",
            "files": [], "complete": true, "labels": [], "checks": [], "approvalsSatisfied": null,
            "protectionSatisfied": null, "conflict": null, "mergeQueued": false,
        })),
        ..RuntimeInput::new(Kind::Assess)
    }
}

/// A run of this kind without a workflow.
pub fn work(kind: Stage, checks: &[Check]) -> RuntimeWorkInput {
    let entity =
        |id: &str| json!({"id": id, "projectId": "project", "revision": 1, "createdAt": 1, "updatedAt": 1});
    let merged = |id: &str, own: Value| {
        let (mut entity, Value::Object(own)) = (entity(id), own) else { unreachable!("a record is an object") };
        entity.as_object_mut().unwrap().extend(own);
        entity
    };
    let baseline = (kind != Stage::Baseline).then_some("baseline");
    let profile = merged(
        "profile",
        json!({
            "name": "Fixture", "checks": plain(checks), "requiredCi": [], "limits": {"activeMs": 60_000, "rounds": 3},
            "stages": [kind], "harnessInstructions": INSTRUCTIONS, "extensions": [], "compatible": true,
            "validated": true, "parentId": null,
        }),
    );
    let run = merged(
        "fixture-work",
        json!({
            "kind": kind, "requestId": null, "logicalKey": "fixture", "actorId": "actor", "originalActorId": "actor",
            "resumedBy": [], "status": "running", "stage": kind, "reason": null, "sourceSha": SHA,
            "baselineId": baseline, "ontologyId": null, "profile": profile, "decisionIds": [], "decisionRevisions": [],
            "basis": "fixture", "activeMs": 0, "rounds": 1, "activeSince": 1, "cancelRequested": false,
            "predecessorId": null, "changes": [], "checks": [], "attempts": [], "model": null, "toolVersion": null,
            "usage": null, "resultId": null,
            // Bounds are the API's to apply; the runner honours whatever was pinned at dispatch.
            "execution": {"stallMs": 300_000, "readTimeoutMs": 30_000, "maxTurns": 1},
        }),
    );
    let project = merged(
        "project",
        json!({
            "name": "Fixture", "status": "active", "profileId": "profile", "baselineId": baseline,
            "ontologyEnabled": kind == Stage::Ontology, "authorityEpoch": 1,
        }),
    );
    typed(json!({
        "run": run, "remainingMs": REMAINING_MS, "project": project,
        "snapshot": {"sha": SHA, "complete": true, "files": [plain(&file("answer.txt", "before"))]},
        "request": {"title": REQUEST_TITLE, "body": "Write after into answer.txt."}, "analysis": null, "decisions": [],
        "ontology": null, "previousFailure": null,
    }))
}

/// The run with the built-in workflow of its stage and checks.
pub fn with_workflow(mut work: RuntimeWorkInput) -> RuntimeWorkInput {
    let profile = &mut work.run.profile;
    profile.workflow = Some(domain::default_workflow(&profile.stages, &profile.checks));
    work
}

/// The run with a workflow of two steps: `writer` hands its change and a note of it to `checker`, which has every
/// registered check and may change nothing.
pub fn writer_and_checker(work: RuntimeWorkInput) -> RuntimeWorkInput {
    let mut work = with_workflow(work);
    let workflow = work.run.profile.workflow.as_mut().unwrap();
    let mut checker = workflow.steps[0].clone();
    let writer = &mut workflow.steps[0];
    writer.id = "writer".to_owned();
    writer.outputs = ["change_candidate", "change_scope", "writer_note"].map(Into::into).into();
    writer.required_checks.clear();
    checker.id = "checker".to_owned();
    checker.inputs.extend(writer.outputs.clone());
    checker.outputs = vec!["development_check_results".to_owned()];
    workflow.entries[0].step_id = "writer".to_owned();
    workflow.handoffs = typed(json!([{"from": "writer", "to": "checker", "artifacts": checker.inputs}]));
    workflow.steps.push(checker);
    work
}

/// Finishes the request as that workflow's `writer`.
pub fn write_answer(turn: &Turn) -> Value {
    turn.write("answer.txt", "after");
    json!({
        "candidate": change("Updated the answer."),
        "artifacts": [{"id": "writer_note", "summary": "answer.txt now contains after."}],
    })
}

/// Answers a step that delivers nothing of its own.
pub fn check_only(_: &Turn) -> Value {
    step(Value::Null)
}

/// The next round of the run: it starts from what the last one left.
pub fn next_round(work: &RuntimeWorkInput, last: &RuntimeWorkResult) -> RuntimeWorkInput {
    let mut next = work.clone();
    next.run.changes = typed(plain(&last.candidate.changes));
    next.run.attempts = vec![RuntimeWorkInputRunAttempt { round: 1, ..Default::default() }];
    next
}

/// A change of which nothing is claimed.
pub fn change(summary: &str) -> Value {
    json!({"kind": "change", "changes": [], "checks": [], "summary": summary, "scopeChanged": false})
}

/// The answer of a workflow step.
pub fn step(candidate: Value) -> Value {
    json!({"candidate": candidate, "artifacts": []})
}

/// A change of which nothing is claimed as the run's own answer: a workflow's step or a build without one.
pub fn change_for(work: &RuntimeWorkInput) -> Value {
    let change = change("Changed.");
    if work.run.profile.workflow.is_some() { step(change) } else { change }
}

/// A candidate a model may answer for a run of this kind.
pub fn candidate(kind: Stage) -> Value {
    let unknown = json!({"status": "unknown", "reason": "Nothing of it is in this fixture."});
    let evidence = json!([{"path": "answer.txt", "digest": digest("before"), "quote": "before"}]);
    let own = match kind {
        Stage::Review => json!({"assessment": {
            "summary": "Review fixture", "findings": [], "impacts": {"ontology": unknown, "workflow": unknown},
            "proposals": [], "uncertainties": ["Review input is required."],
        }}),
        Stage::Baseline => json!({
            "summary": "Reviewed the fixed answer.",
            "coverage": [{"path": "answer.txt", "status": "analyzed", "reason": "Read the tracked text."}],
            "changes": [], "conflicts": [], "toolVersion": "untrusted-model-version",
        }),
        Stage::Ontology => json!({
            "turtle": r#"@prefix ex: <https://example.test/> . ex:answer ex:name "Answer" ."#, "concepts": [],
            "relations": [], "uncertainties": ["Needs validation."], "toolVersion": "untrusted-model-version",
        }),
        Stage::Analysis => json!({"analysis": {
            "kind": "clarification", "summary": "The intended rule needs clarification.",
            "affectedPaths": ["answer.txt"], "checkCandidates": ["Read the answer after implementation."],
            "evidence": evidence, "importance": "unknown", "uncertainties": ["The meaning needs confirmation."],
            "contractChanges": false,
        }}),
        Stage::Decision => json!({
            "title": "Reviewed answer behavior", "body": "Preserve the fixed request for review.",
            "verification": ["Read the answer."], "prerequisites": [], "adoptionPrerequisites": [],
            "scope": {
                "contextIds": ["answer"], "ruleIds": ["answer-rule"], "handoffIds": [], "scenarioIds": ["read-answer"],
                "owner": {
                    "path": "docs/adr/answer/0001-answer.md", "question": "Which answer is returned?",
                    "boundary": "Answer behavior", "mode": "new", "rationale": "There is no existing owner.",
                    "branchOf": null,
                },
            },
        }),
        Stage::Change => return change("Updated the answer."),
    };
    let mut candidate = json!({"kind": kind});
    candidate.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
    candidate
}

/// A complete pull request review with these defects.
pub fn review_of(defects: Value) -> Value {
    json!({
        "perspectives": [], "similar": [], "fixedCategories": [], "newStructure": null, "newIntegration": null,
        "newDependency": null, "weakening": {"weakens": null, "reasons": [], "evidence": []}, "defects": defects,
        "importance": "unknown", "importanceEvidence": [], "effects": [], "fastLane": null, "uncertainties": [],
    })
}

/// A process that ended on its own with exit code 0.
pub fn completed(stdout: &str) -> ExitResult {
    ExitResult { code: Some(0), stdout: stdout.to_owned(), terminated: true, ..ExitResult::default() }
}

/// The events of a one-shot Codex invocation with this answer and usage.
pub fn one_shot(answer: &Value, input_tokens: i64, output_tokens: i64) -> ExitResult {
    let text = answer.as_str().map_or_else(|| answer.to_string(), str::to_owned);
    let events = [
        json!({"type": "item.completed", "item": {"type": "reasoning", "text": "private-reasoning-marker"}}),
        json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}}),
        json!({"type": "turn.completed", "usage": {"input_tokens": input_tokens, "output_tokens": output_tokens}}),
    ];
    completed(&events.map(|event| event.to_string()).join("\n"))
}
