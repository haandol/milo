use cruntime::ProbeReceiptBaseStatus;
use cstore::{
    BenchmarkArmResultStatus, CiCheck, CiCheckStatus, PullTierLabel, RemotePull, RemotePullState, RunKind,
    RunStatus,
};
use domain::*;

use crate::support::{check, passed_results, texts, unit_check};

#[test]
fn a_check_is_identified_by_its_name_and_command() {
    let command = texts(&["node", "--test"]);
    assert_eq!(check_identity("test", &command), check_identity("test", &command.clone()));
    assert_ne!(check_identity("test", &command), check_identity("test", &command[..1]));
    assert_ne!(check_identity("a b", &texts(&["c"])), check_identity("a", &texts(&["b", "c"])));
}

#[test]
fn change_checks_hold_only_when_every_registered_occurrence_passed() {
    let integration = check("test", &["node", "--test", "integration.js"]);
    let registered = [unit_check(), integration.clone(), unit_check()];
    assert!(change_checks_held(&registered, &passed_results(&registered)));
    let duplicated = passed_results(&[unit_check(), integration.clone(), integration]);
    assert!(!change_checks_held(&registered, &duplicated), "a duplicate stood in for a missing occurrence");
    assert!(!change_checks_held(&registered, &passed_results(&registered[..2])), "a missing occurrence held");
    let mut failed = passed_results(&registered);
    (failed[1].status, failed[1].exit_code) = (ProbeReceiptBaseStatus::Failed, Some(1));
    assert!(!change_checks_held(&registered, &failed));
    let mut unknown = passed_results(&registered);
    unknown[0].exit_code = None;
    assert!(!change_checks_held(&registered, &unknown), "a passed result without an exit code held");

    assert!(change_checks_held(&[], &[]), "a bootstrap change without results does not hold");
    assert!(!change_checks_held(&[], &passed_results(&[unit_check()])));
    assert!(!development_checks_passed(&[], &[]), "no registered check passed");
}

#[test]
fn recorded_checks_pass_as_the_registered_checks_results_do() {
    let registered: Vec<cstore::DevelopmentCheck> =
        [check("test", &["npm", "test"]), check("lint", &["npm", "run", "lint"])]
            .iter()
            .map(stored_check)
            .collect();
    let results = |second: Option<f64>| -> Vec<cstore::CheckResult> {
        registered
            .iter()
            .zip([Some(0.0), second])
            .map(|(check, exit_code)| cstore::CheckResult {
                name: check.name.clone(),
                command: check.command.clone(),
                exit_code,
                ..cstore::CheckResult::new(BenchmarkArmResultStatus::Passed)
            })
            .collect()
    };
    assert!(recorded_checks_passed(&registered, &results(Some(0.0))));
    assert!(recorded_checks_passed(&registered, &results(Some(-0.0))), "JavaScript reads -0 as 0");
    for exit_code in [Some(0.5), Some(1.0), None] {
        assert!(!recorded_checks_passed(&registered, &results(exit_code)), "exit code {exit_code:?} passed");
    }
    assert!(!recorded_checks_passed(&registered, &results(Some(0.0))[..1]), "a missing occurrence passed");
    let mut failed = results(Some(0.0));
    failed[0].status = BenchmarkArmResultStatus::Failed;
    assert!(!recorded_checks_passed(&registered, &failed));
    let mut other = results(Some(0.0));
    other[1].command = texts(&["npm", "test"]);
    assert!(!recorded_checks_passed(&registered, &other), "another check's command passed");
    assert!(!recorded_checks_passed(&[], &[]));
}

#[test]
fn an_external_check_passes_only_for_the_head_and_target_it_attests() {
    let attested = CiCheck {
        name: "ci".to_owned(),
        trusted: true,
        enforced: true,
        head_sha: "head".to_owned(),
        base_sha: Some("base".to_owned()),
        ..CiCheck::new(CiCheckStatus::Passed)
    };
    let pull = |checks: Vec<CiCheck>| RemotePull {
        head_sha: "head".to_owned(),
        base_sha: "base".to_owned(),
        checks,
        ..RemotePull::new(RemotePullState::Open)
    };
    let required = texts(&["ci"]);
    assert!(external_checks_passed(&required, &pull(vec![attested.clone()])));
    let other = CiCheck { status: CiCheckStatus::Failed, ..attested.clone() };
    assert!(external_checks_passed(&required, &pull(vec![other.clone(), attested.clone()])));
    let refused = [
        other,
        CiCheck { trusted: false, ..attested.clone() },
        CiCheck { enforced: false, ..attested.clone() },
        CiCheck { head_sha: "older".to_owned(), ..attested.clone() },
        CiCheck { base_sha: Some("older".to_owned()), ..attested.clone() },
        CiCheck { base_sha: None, ..attested.clone() },
        CiCheck { name: "another".to_owned(), ..attested.clone() },
    ];
    for check in refused {
        assert!(!external_checks_passed(&required, &pull(vec![check.clone()])), "{check:?} passed");
    }
    assert!(!external_checks_passed(&texts(&["ci", "lint"]), &pull(vec![attested.clone()])));
    assert!(!external_checks_passed(&[], &pull(vec![attested])), "an empty requirement passed");
}

#[test]
fn a_run_ends_completed_failed_or_cancelled() {
    let ended: Vec<RunStatus> = RunStatus::ALL.iter().copied().filter(|status| run_ended(*status)).collect();
    assert_eq!(ended, [RunStatus::Cancelled, RunStatus::Completed, RunStatus::Failed]);
    assert!(IN_FLIGHT_STATUSES.iter().all(|status| !run_ended(*status)));
}

#[test]
fn only_a_change_without_a_registered_check_is_a_bootstrap_change() {
    let checks = [stored_check(&unit_check())];
    assert!(bootstrap_change(RunKind::Change, &[]));
    assert!(!bootstrap_change(RunKind::Change, &checks) && !bootstrap_change(RunKind::Analysis, &[]));
}

#[test]
fn names_compare_trimmed_and_in_lowercase() {
    assert_eq!(normalize_name("\u{feff}\u{a0} In Progress\n"), "in progress");
    assert_eq!(normalize_name("검토 ΟΔΟΣ"), "검토 οδος");
    // JavaScript trims no U+0085.
    assert_eq!(normalize_name("\u{85}Done"), "\u{85}done");
}

#[test]
fn a_higher_tier_needs_more_review() {
    use PullTierLabel::{High, Low, Medium};
    assert_eq!([Low, Medium, High].map(tier_rank), [0, 1, 2]);
    assert!(tier_above(High, Medium) && tier_above(Medium, Low));
    assert!(!tier_above(Medium, Medium) && !tier_above(Low, High));
}

#[test]
fn a_request_is_cited_by_its_title_and_body() {
    assert_eq!(request_statement_text("Fix", "Repair the guide."), "Fix\n\nRepair the guide.");
    assert_eq!(REQUEST_STATEMENT_PATH, "milo://request");
}
