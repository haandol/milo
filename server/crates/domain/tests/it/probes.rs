use std::sync::LazyLock;

use cruntime::{
    EEncoding, ProbeReceipt, ProbeReceiptBase, ProbeReceiptBaseStatus, ProbeReceiptCandidate, RuntimeSnapshot,
    RuntimeSnapshotFile, RuntimeSnapshotFileKind, TicketReviewScenarioBehavior,
};
use cstore::{
    BusinessScenario, ScenarioVerification, ScenarioVerificationKind, Source, TierFactsBoundariesSource, WorkScope,
    WorkScopeCoverage, WorkScopeCoverageContexts, WorkScopeCoverageFlows, WorkScopeCoverageHandoffs,
    WorkScopeCoverageRules,
};
use domain::*;
use jsjson::Value;

/// The recorded behaviour of the probe and repair evidence rules.
static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/typescript-probes.json")).unwrap());

/// The recorded cases of a rule, each with its name; a case of `spans` and `stalls` has none.
fn cases(rule: &str) -> impl Iterator<Item = (String, &'static Value)> {
    let cases = list(&RECORDED, rule);
    assert!(!cases.is_empty(), "no case of {rule}");
    cases.iter().map(|case| (js::string(case.member("name")).to_string(), case))
}

/// The recorded member, which the case must have.
fn recorded<'a>(case: &'a Value, member: &str) -> &'a Value {
    let value = case.member(member);
    assert!(!value.is_undefined(), "the recording has no {member}");
    value
}

fn text(case: &Value, member: &str) -> String {
    recorded(case, member).as_js().unwrap().to_str().unwrap().to_owned()
}

fn number(case: &Value, member: &str) -> f64 {
    recorded(case, member).as_number().unwrap()
}

fn list<'a>(case: &'a Value, member: &str) -> &'a [Value] {
    recorded(case, member).as_array().unwrap()
}

fn language(case: &Value) -> Language {
    if text(case, "language") == "ko" { Language::Korean } else { Language::English }
}

#[test]
fn a_probe_proves_a_scenario_only_by_the_expected_outcomes() {
    use ProbeReceiptBaseStatus::{Failed, Passed, Unknown};
    use TicketReviewScenarioBehavior::{Changed, Preserved};
    let cases = [
        (Some(Changed), Failed, Passed, ProbeProof::Executed),
        (Some(Changed), Failed, Failed, ProbeProof::Failed),
        (Some(Changed), Passed, Passed, ProbeProof::None),
        (Some(Changed), Passed, Failed, ProbeProof::None),
        (Some(Changed), Unknown, Passed, ProbeProof::None),
        (Some(Changed), Failed, Unknown, ProbeProof::None),
        (Some(Preserved), Passed, Passed, ProbeProof::Executed),
        (Some(Preserved), Passed, Failed, ProbeProof::Failed),
        (Some(Preserved), Failed, Passed, ProbeProof::None),
        (Some(Preserved), Failed, Failed, ProbeProof::None),
        (Some(Preserved), Passed, Unknown, ProbeProof::None),
        (None, Failed, Passed, ProbeProof::None),
    ];
    for (behavior, base, candidate, proof) in cases {
        let receipt = ProbeReceipt::new(ProbeReceiptBase::new(base), ProbeReceiptCandidate::new(candidate));
        assert_eq!(probe_evidence(behavior, Some(&receipt)), proof, "{behavior:?} {base} -> {candidate}");
    }
    assert_eq!(probe_evidence(Some(Changed), None), ProbeProof::None);
}

#[test]
fn quoted_probe_text_is_withheld_as_recorded() {
    assert_eq!(text(&RECORDED, "marker"), PROBE_TEXT_WITHHELD);
    for (name, case) in cases("texts") {
        let written = recorded(case, "text").as_js().unwrap();
        let shown = without_probe_text(written, list(case, "probes"));
        assert_eq!(Value::from(&shown), *recorded(case, "result"), "{name}");
        assert!(shown.length() <= written.length(), "{name} was lengthened");
    }
}

#[test]
fn a_probe_that_is_not_of_its_type_withholds_what_it_holds() {
    let probes = jsjson::parse(
        r#"[null, {}, {"command": "run", "files": [7, {"path": 1, "content": "assert total == 42, the sum of the orders"}]},
            {"command": ["pytest-all", 3, "x"], "files": null}]"#,
    )
    .unwrap();
    let written = "The last run printed assert total == 42, the sum of the orders of pytest-all  x";
    let shown = without_probe_text(written, probes.as_array().unwrap());
    assert_eq!(shown, format!("The last run printed {PROBE_TEXT_WITHHELD} of {PROBE_TEXT_WITHHELD}"));
}

#[test]
fn a_stall_reads_in_minutes_or_rounded_seconds() {
    for (_, case) in cases("spans") {
        let ms = number(case, "ms");
        assert_eq!(stall_span(ms, language(case)), text(case, "result"), "{ms}");
    }
}

#[test]
fn a_stall_reason_names_the_process_that_stalled() {
    for (_, case) in cases("stalls") {
        // Recorded as null for a round that names no process.
        let process = recorded(case, "stalledProcess").as_js().map(|process| process.lossy()).unwrap_or_default();
        assert_eq!(stall_reason(&process, number(case, "stallMs"), language(case)), text(case, "result"));
    }
}

#[test]
fn each_failing_required_ci_is_a_failed_check_of_untrusted_text() {
    for (name, case) in cases("ciRepairs") {
        let failures: Vec<cstore::CiFailure> = jsjson::from_value(recorded(case, "failures").clone()).unwrap();
        assert_eq!(ci_repair_evidence(&failures).to_json(), recorded(case, "result").to_json(), "{name}");
    }
}

#[test]
fn a_repair_round_receives_what_the_last_round_did_not_meet() {
    for (name, case) in cases("attempts") {
        for evidence in list(case, "evidence") {
            let repair = repair_evidence(recorded(case, "attempt"), number(evidence, "stallMs"));
            assert_eq!(repair.to_json(), recorded(evidence, "result").to_json(), "{name}");
        }
    }
}

#[test]
fn rounds_that_failed_the_same_way_share_a_signature() {
    for (name, case) in cases("attempts") {
        let signature = failure_signature(recorded(case, "attempt"));
        assert_eq!(Value::or_null(signature), *recorded(case, "signature"), "{name}");
    }
}

#[test]
fn a_failure_repeats_only_over_consecutive_rounds() {
    for (name, case) in cases("sequences") {
        assert_eq!(Value::from(repeats_failure(list(case, "attempts"))), *recorded(case, "result"), "{name}");
    }
}

/// The recorded scope; the recording holds only its scenarios' behaviors.
fn scope(recorded: &Value) -> Option<WorkScope> {
    let scenarios = recorded.member("scenarios").as_array()?;
    let undecided = cstore::SStatus::Unknown;
    let coverage = WorkScopeCoverage::new(
        WorkScopeCoverageContexts::new(undecided),
        WorkScopeCoverageFlows::new(undecided),
        WorkScopeCoverageHandoffs::new(undecided),
        WorkScopeCoverageRules::new(undecided),
    );
    let scenarios = scenarios.iter().map(|scenario| BusinessScenario {
        behavior: scenario.member("behavior").as_js().map(|text| text.to_str().unwrap().parse().unwrap()),
        ..BusinessScenario::new(
            Source::Request,
            ScenarioVerification::new(ScenarioVerificationKind::NewTest, Source::Request),
        )
    });
    Some(WorkScope {
        scenarios: scenarios.collect(),
        ..WorkScope::new(TierFactsBoundariesSource::Source, coverage)
    })
}

#[test]
fn a_change_of_code_must_add_a_test_the_base_lacked() {
    let files = list(recorded(&RECORDED, "snapshot"), "files").iter().map(|file| RuntimeSnapshotFile {
        path: text(file, "path"),
        ..RuntimeSnapshotFile::new(EEncoding::Utf8, RuntimeSnapshotFileKind::Text)
    });
    let snapshot = RuntimeSnapshot { files: files.collect(), ..Default::default() };
    for (name, case) in cases("changes") {
        let changes: Vec<cstore::FileChange> = jsjson::from_value(recorded(case, "changes").clone()).unwrap();
        assert_eq!(Value::from(changes_code(&changes)), *recorded(case, "changesCode"), "{name}");
        let added: Value = added_test_paths(&snapshot, &changes).into_iter().collect();
        assert_eq!(added, *recorded(case, "addedTestPaths"), "{name}");
        for judged in list(case, "requiresNewTest") {
            let (scope_name, held) =
                cases("scopes").find(|(name, _)| *name == text(judged, "scope")).expect("the scope is recorded");
            let required = requires_new_test(scope(recorded(held, "scope")).as_ref(), &snapshot, &changes);
            assert_eq!(Value::from(required), *recorded(judged, "result"), "{name}, {scope_name}");
        }
    }
}
