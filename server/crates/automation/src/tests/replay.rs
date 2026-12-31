//! Every recorded call, made again from the same records, provider and runner answers and time.

use std::sync::Mutex;

use jsjson::{Object, Value, arr, obj};
use replaytest::ports::{Answer, Case, replay};
use store::Kind;

use super::failed_check::reviews_failed_head;
use super::support::{FIXTURE, Services};

/// Whether the recorded call merged a GitHub pull request whose protection requires fewer approvals than its tier, which
/// Milo leaves to people (see [`super::merges`]).
fn merges_unprotected(case: &Case) -> bool {
    if case.call != "merge" || case.source.iter().all(|call| call.operation != "merge") {
        return false;
    }
    let records = FIXTURE.records(case.before);
    let project = records.object(Kind::Projects, &case.args.text("projectId"));
    let is_github = project.object("connection").is_some_and(|connection| connection.text("provider") == "github");
    let pull = records.object(Kind::Pulls, &case.args.text("id"));
    let needed = pull.member("tierJudgment").member("requiredApprovals").as_number().unwrap_or_default();
    let protection = case.source[0].answer.member("requiredApprovals").as_number();
    is_github && protection.is_some_and(|protection| protection < needed)
}

/// It asks the provider and the runner the same, answers the same result or failure, writes the same records and audit
/// entries and calls the same hooks: tier processing of a pull request, its display, reviewer requests and merge, a raise
/// and its withdrawal, examples, rubric drafts, validations, activation, pause and archive, the processing mode and its
/// withdrawals, and what the control service and the wiring call.
///
/// Three kinds of recorded calls are left out: those from records the store refuses, which say nothing of the service, and
/// the two of which the contract changed since.
#[tokio::test(flavor = "multi_thread")]
async fn every_recorded_call_does_the_same_again() {
    let is_replayed =
        |case: &Case| FIXTURE.is_canonical(case) && !merges_unprotected(case) && !reviews_failed_head(case);
    let differences =
        replay(&FIXTURE, is_replayed, async |case, world| Services::of(world, case).call(world, case).await).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Whether the recorded call made a new judgment of a pull request.
fn judges(case: &Case) -> bool {
    let judgments = |state| {
        let pulls = FIXTURE.records(state).objects(Kind::Pulls).into_iter();
        pulls.map(|pull| (pull.text("id"), pull.member("tierJudgment").to_json())).collect::<Vec<_>>()
    };
    let before = judgments(case.before);
    let is_new = |judged: &(String, String)| judged.1 != "null" && !before.contains(judged);
    case.failure.is_none() && judgments(case.after).iter().any(is_new) && FIXTURE.is_canonical(case)
}

/// Takes the strength out of the facts and of the judgment of a pull request.
fn take_strengths(pull: &mut Object) -> [Option<Value>; 2] {
    let facts = pull.object_mut("tierBasis").and_then(|basis| basis.object_mut("facts"));
    let fixed = facts.and_then(|facts| facts.delete("verificationStrength"));
    let judgment = pull.object_mut("tierJudgment");
    let shown = judgment.and_then(|judgment| judgment.delete("verificationStrength"));
    [fixed, shown]
}

/// The recorded calls that judged a pull request, made again with the project's verification strength fixed: each judgment
/// shows the strength its facts fixed, and everything else is as recorded, the tier included. The recorded profiles declare
/// no kind of check, so static checks and tests are missing, and a project that declares no kind keeps its tier.
///
/// Calls on a pull request with a tier comment are left out: its text shows the strength.
#[tokio::test(flavor = "multi_thread")]
async fn a_judgment_fixes_the_verification_strength_and_changes_no_tier() {
    let is_commented = |case: &Case| {
        FIXTURE.records(case.after).objects(Kind::Pulls).iter().any(|pull| pull.truthy("tierComment"))
    };
    let strengths = Mutex::new(Vec::new());
    let is_replayed = |case: &Case| judges(case) && !is_commented(case) && !reviews_failed_head(case);
    let differences = replay(&FIXTURE, is_replayed, async |case, world| {
        let mut result = Services::over(world, |delivery| delivery).call(world, case).await;
        if let Ok(Answer::Record(Kind::Pulls, pull)) = &mut result {
            take_strengths(pull);
        }
        let mut found = Vec::new();
        world
            .edit(|kind, record| {
                if kind == Kind::Pulls {
                    found.push(take_strengths(record));
                }
            })
            .await;
        strengths.lock().unwrap().extend(found);
        result
    });
    let differences = differences.await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
    let mut strengths = strengths.into_inner().unwrap();
    // A judgment synthesized again from the facts of an earlier one, as after a raise, keeps what those facts hold.
    strengths.retain(|strengths| *strengths != [None, None]);
    assert!(!strengths.is_empty(), "no judgment was made");
    let none_declared =
        Value::from(obj! { "kinds" => arr!["other"], "missing" => arr!["static", "test"], "declared" => false });
    for strength in strengths.as_flattened() {
        assert_eq!(strength.as_ref(), Some(&none_declared));
    }
}

/// A UI test report whose candidate failed its UI test changes nothing about the judgment of the pull request: every
/// recorded call that judged one is made again with that report on every change run, and does the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_ui_test_report_changes_no_tier_or_eligibility() {
    let scenario =
        obj! { "scenarioId" => "lookup", "base" => "passed", "candidate" => "failed", "screenshots" => 1 };
    let report = Value::from(obj! {
        "reportId" => "report",
        "round" => 1,
        "planRevision" => 1,
        "status" => "ran",
        "skipReason" => Value::Null,
        "scenarios" => arr![scenario],
        "refused" => 0,
    });
    let is_change = |kind, record: &Object| kind == Kind::Runs && record.text("kind") == "change";
    let is_replayed = |case: &Case| judges(case) && !reviews_failed_head(case);
    let differences = replay(&FIXTURE, is_replayed, async |case, world| {
        world
            .edit(|kind, record| {
                if is_change(kind, record) {
                    record.set("uiTestReport", &report);
                }
            })
            .await;
        let result = Services::of(world, case).call(world, case).await;
        let mut lost = false;
        world
            .edit(|kind, record| {
                if is_change(kind, record) {
                    lost |= record.delete("uiTestReport").as_ref() != Some(&report);
                }
            })
            .await;
        if lost {
            world.recording.note("a run lost its report".to_owned());
        }
        result
    });
    let differences = differences.await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}
