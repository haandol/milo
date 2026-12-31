use cstore::ImprovementPointEnforcement::{Guidance, HarnessCheck, Registered};
use cstore::{
    BenchmarkArmResultStatus, Cause, CheckResult, Evolution, EvolutionStatus, FileChange, ImprovementPoint,
    ImprovementPointEnforcement, ImprovementPointProposal, Run, RunImprovement, RunKind, RunStatus,
};
use factory_loop_domain::*;
use jsjson::{arr, obj};

use crate::support::*;

const GUIDE_CHECK: &str = "checks:\n  - name: guide\n    command: [node, scripts/guide-check.mjs]";

fn enforcement(changes: &[FileChange]) -> ChangeEnforcement {
    let base = snapshot(&[
        ("MILO.md", &definition(GUIDE_CHECK, "Work carefully.")),
        ("scripts/guide-check.mjs", "check()\n"),
        ("AGENTS.md", "Rules.\n"),
    ]);
    improvement_changes(&base, changes, &[check("test", &["node", "--test"])]).enforcement
}

fn enforcing(added: &[&str], harness: &[&str]) -> ChangeEnforcement {
    ChangeEnforcement { added: strings(added), harness: strings(harness) }
}

fn point(id: &str, registered_check: Option<&str>, check_required: Option<bool>) -> ImprovementPoint {
    ImprovementPoint {
        id: id.to_owned(),
        request_ids: strings(&["r-1", "r-2"]),
        check_required,
        proposal: ImprovementPointProposal {
            registered_check: registered_check.map(str::to_owned),
            ..ImprovementPointProposal::default()
        },
        ..ImprovementPoint::new(Cause::InstructionIgnored)
    }
}

#[test]
fn enforcement_follows_what_the_changes_write_and_not_what_the_proposal_claims() {
    let claiming = point("p-1", Some("A lint rule checks the layer imports."), None);
    // A new check registered in the definition is a registered check.
    let layers = format!("{GUIDE_CHECK}\n  - name: layers\n    command: [node, scripts/layers.mjs]");
    let added = enforcement(&[
        write("MILO.md", &definition(&layers, "Work carefully.")),
        write("scripts/layers.mjs", "process.exit(0)\n"),
    ]);
    assert_eq!(added, enforcing(&["layers"], &[]));
    assert_eq!(enforced_point(&claiming, &added), Registered);
    // Changing the script an existing registered check runs is a harness check.
    let harness = enforcement(&[write("scripts/guide-check.mjs", "check()\nlayers()\n")]);
    assert_eq!(harness, enforcing(&[], &["guide"]));
    assert_eq!(enforced_point(&claiming, &harness), HarnessCheck);
    // A point that claims a check while the changes only write guidance is guidance: the claim alone is no check.
    let guidance = enforcement(&[
        write("AGENTS.md", "Rules.\nKeep the layers apart.\n"),
        write("MILO.md", &definition(GUIDE_CHECK, "Work carefully.\nKeep the layers apart.")),
    ]);
    assert_eq!(guidance, enforcing(&[], &[]));
    assert_eq!(enforced_point(&claiming, &guidance), Guidance);
    // A point that plans guidance stays guidance even beside a check another point added.
    assert_eq!(enforced_point(&point("p-2", None, None), &added), Guidance);
    // Removing a file a check runs enforces nothing.
    assert_eq!(enforcement(&[remove("scripts/guide-check.mjs")]), enforcing(&[], &[]));
}

#[test]
fn every_enforced_check_is_named_the_added_ones_first() {
    assert_eq!(enforcing(&["layers"], &["guide"]).checks(), ["layers", "guide"]);
}

#[test]
fn a_point_needing_a_check_that_only_guidance_enforces_is_built_again() {
    let points =
        [point("p-1", Some("A lint rule checks the layer imports."), Some(true)), point("p-2", None, None)];
    let problems =
        unenforced_points(&points, &enforcement(&[write("AGENTS.md", "Rules.\nKeep the layers apart.\n")]));
    assert_eq!(
        problems,
        ["개선점 p-1의 원인은 지침 문장으로 고친 뒤 다시 나와 등록 검사나 하네스 검사로 막아야 합니다."]
    );
    let harness = enforcement(&[write("scripts/guide-check.mjs", "layers()\n")]);
    assert_eq!(unenforced_points(&points, &harness), [""; 0]);
}

#[test]
fn a_point_recorded_without_a_kind_is_enforced_as_its_proposal_plans() {
    let points: Vec<ImprovementPoint> = decode(&arr![
        obj! {
            "id" => "p-1",
            "cause" => "instruction_ignored",
            "requestIds" => ["r-1", "r-4"],
            "proposal" => obj! { "before" => "b", "after" => "a", "reason" => "r", "registeredCheck" => "lint" },
        },
        obj! {
            "id" => "p-2",
            "cause" => "environment_gap",
            "requestIds" => ["r-2"],
            "proposal" => obj! { "before" => "b", "after" => "a", "reason" => "r", "noCheckReason" => "none" },
        },
        obj! { "id" => "p-3", "cause" => "environment_gap", "requestIds" => ["r-3"] },
    ]);
    let kinds: Vec<ImprovementPointEnforcement> = points.iter().map(enforcement_of).collect();
    assert_eq!(kinds, [Registered, Guidance, Guidance]);
    assert!(unenforced_points(&points, &ChangeEnforcement::default()).is_empty());
    assert_eq!(
        enforcement_lines(&points),
        [
            "- p-1 (instruction_ignored): 근거 요청 r-1, r-4 · 강제 방식: 등록 검사",
            "- p-2 (environment_gap): 근거 요청 r-2 · 강제 방식: 지침 문장",
            "- p-3 (environment_gap): 근거 요청 r-3 · 강제 방식: 지침 문장",
            "지침 문장만으로 고친 개선점: 2개",
        ]
    );
}

#[test]
fn a_blank_check_is_no_plan_for_one() {
    assert_eq!(proposed_enforcement(Some(" \u{feff}\n")), Guidance);
}

/// A batch of three points whose bundle `e-1` answers for the check `layers`.
fn batch() -> Run {
    let points = vec![
        ImprovementPoint { enforcement: Some(Registered), ..point("p-1", None, None) },
        ImprovementPoint { enforcement: Some(Guidance), ..point("p-2", None, None) },
        point("p-3", None, None),
    ];
    Run {
        improvement: Some(RunImprovement {
            evolution_id: Some("e-1".to_owned()),
            enforcing_checks: Some(strings(&["layers"])),
            points,
            ..RunImprovement::default()
        }),
        ..Run::new(RunKind::Change, RunStatus::Completed)
    }
}

/// A product change run that ended at 1200 with one failed check, `failed`.
fn checked_run(created_at: f64, status: RunStatus, failed: &str) -> Run {
    Run {
        request_id: Some("req".to_owned()),
        created_at,
        updated_at: 1_200.0,
        checks: vec![CheckResult { name: failed.to_owned(), ..CheckResult::new(BenchmarkArmResultStatus::Failed) }],
        ..Run::new(RunKind::Change, status)
    }
}

#[test]
fn the_measure_shows_the_guidance_share_and_the_runs_an_added_check_failed_in_the_window() {
    let runs = [
        batch(),
        checked_run(1_100.0, RunStatus::Failed, "layers"),
        // Failed on a check no batch answers for, started before the activation, and passed in the end.
        checked_run(1_100.0, RunStatus::Failed, "test"),
        checked_run(900.0, RunStatus::Failed, "layers"),
        checked_run(1_100.0, RunStatus::Completed, "layers"),
    ];
    let records = LoopRecords { runs: runs.iter().collect(), ..LoopRecords::default() };
    let bundle = |status| Evolution { id: "e-1".to_owned(), adopted_at: Some(1_000.0), ..Evolution::new(status) };
    let adopted = [bundle(EvolutionStatus::Adopted)];
    assert_eq!(
        enforcement_measure(&records, &adopted, &(0.0..2_000.0)),
        // The point recorded without a kind plans no registered check: guidance.
        EnforcementMeasure { points: 3, guidance: 2, guidance_share: Some(2.0 / 3.0), check_failures: 1 }
    );
    // A window without the activation counts no points; the failure in it still counts.
    assert_eq!(
        enforcement_measure(&records, &adopted, &(1_100.0..2_000.0)),
        EnforcementMeasure { check_failures: 1, ..EnforcementMeasure::default() }
    );
    // A batch whose bundle was never adopted answers for nothing.
    let proposed = [bundle(EvolutionStatus::Proposed)];
    assert_eq!(enforcement_measure(&records, &proposed, &(0.0..2_000.0)), EnforcementMeasure::default());
}

#[test]
fn a_bundle_recorded_without_its_adoption_time_was_activated_at_its_last_update() {
    let bundle = Evolution { updated_at: 7.0, ..Evolution::new(EvolutionStatus::Adopted) };
    assert_eq!(activated_at(&bundle), 7.0);
    assert_eq!(activated_at(&Evolution { adopted_at: Some(5.0), ..bundle }), 5.0);
}
