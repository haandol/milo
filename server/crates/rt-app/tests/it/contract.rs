//! What the runtime's documents take and refuse.

use serde_json::json;

use crate::support::{OTHER_REVISION, REVISION, work_input};

#[test]
fn a_review_input_takes_no_member_that_bears_authority() {
    let mut input = json!({
        "kind": "assess", "snapshot": work_input("change", 5_000)["snapshot"], "remainingMs": 500, "ontology": null,
        "rubric": null, "request": null, "behaviors": [],
        "pull": {
            "remoteId": "1", "url": "https://example.test/pull/1", "branch": "topic", "baseBranch": "main",
            "headSha": REVISION, "baseSha": OTHER_REVISION, "state": "open", "draft": false, "title": "Docs",
            "files": [], "complete": true, "labels": [], "checks": [], "approvalsSatisfied": null,
            "protectionSatisfied": null, "conflict": null, "mergeQueued": false,
        },
    });
    cruntime::validate("runtimeInput", input.to_string().as_bytes()).unwrap();
    input["grants"] = json!({ "secret": "forbidden" });
    assert!(cruntime::validate("runtimeInput", input.to_string().as_bytes()).is_err());
}

#[test]
fn a_control_names_its_input_and_a_revision_of_forty_digits() {
    let status = json!({ "version": 1, "operation": "status", "workId": "w", "expectedRevision": REVISION });
    let probe = json!({ "version": 1, "operation": "probe", "expectedRevision": "b".repeat(64) });
    for control in [status, probe] {
        assert!(cruntime::validate("runtimeControl", control.to_string().as_bytes()).is_err(), "{control}");
    }
}

#[test]
fn a_profile_of_many_checks_and_a_sha_256_commit_are_kept() {
    let commit = "b".repeat(64);
    let mut work = work_input("change", 5_000);
    let checks: Vec<_> = (0..40).map(|n| json!({ "name": format!("check-{n}"), "command": ["true"] })).collect();
    work["run"]["profile"]["checks"] = checks.into();
    work["run"]["sourceSha"] = commit.clone().into();
    work["snapshot"]["sha"] = commit.clone().into();
    let input: cruntime::RuntimeInput =
        cruntime::decode(json!({ "kind": "perform", "work": work }).to_string().as_bytes()).unwrap();
    let work = input.work.unwrap();
    assert_eq!(work.snapshot.sha, commit);
    assert_eq!(work.run.profile.checks.len(), 40);
}
