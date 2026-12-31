//! How a change weakens the tests and checks that would catch its mistakes.

use cstore::{TierFacts, TierFactsWeakening};

use crate::facts::{CI_REPAIR, facts_of, facts_under, replay};
use crate::support::{Fixed, file_changes, snapshot, texts};

const CHANGES: &str = "weakening changes > ";
const TESTS: &str = "test weakening in every language > ";
const UNNAMED_TESTS: &str =
    "test weakening in every language > tests no path rule names, found by their language markers > ";
const WORKFLOW: &str = ".github/workflows/ci.yml";

fn weakenings(section: &str, test: &str) -> Vec<TierFactsWeakening> {
    facts_of(&format!("{section}{test}")).into_iter().map(|facts| facts.weakening).collect()
}

fn changed(weakening: &TierFactsWeakening) -> &[String] {
    weakening.changed_assertions.as_deref().unwrap()
}

/// The files whose tests the change weakens, however it does.
fn weakened_tests(weakening: &TierFactsWeakening) -> Vec<&String> {
    let TierFactsWeakening { deleted_tests, removed_assertions, .. } = weakening;
    deleted_tests.iter().chain(removed_assertions).chain(changed(weakening)).collect()
}

#[test]
fn whether_the_fixed_commits_hold_the_evidence_is_always_stated() {
    let test = "clears the presumption of a CI change only with review evidence found at the base or the head";
    for weakening in weakenings(CHANGES, test) {
        assert!(weakening.evidence_matched.is_some());
    }
}

#[test]
fn a_required_job_is_removed_whatever_text_still_names_it() {
    let test = "reads the removal of a required job by the pipeline jobs, whatever text still names it";
    let removed: Vec<Vec<String>> =
        weakenings(CHANGES, test).into_iter().map(|weakening| weakening.removed_checks).collect();
    let workflow = texts(&[".github/workflows/ci.yml test"]);
    assert_eq!(removed[..4], [workflow.clone(), workflow, texts(&[".gitlab-ci.yml test"]), Vec::new()]);
}

#[test]
fn a_required_check_no_job_can_be_read_for_is_removed_when_a_deleted_line_names_it() {
    let found = weakenings(
        CHANGES,
        "treats a required check it cannot read by jobs as removed when a deleted line names it",
    );
    assert_eq!(found[0].removed_checks, texts(&["Jenkinsfile test (작업 단위로 판정하지 못함)"]));
    assert!(found[1].removed_checks.is_empty(), "{:?}", found[1]);
}

#[test]
fn fewer_assertion_lines_are_removed_assertions() {
    let found = weakenings(
        CHANGES,
        "presumes a test change that deletes an assertion line weakening, whatever the net count",
    );
    assert_eq!(found.last().unwrap().removed_assertions, texts(&["tests/total.test.ts"]));
}

#[test]
fn a_deleted_line_of_a_test_weakens_it_whatever_its_assertion_syntax() {
    for (test, facts) in facts_under(&format!("{TESTS}reads a deleted line of ")) {
        let path = test.strip_suffix(" as weakening whatever its assertion syntax").unwrap();
        let weakening = &facts[0].weakening;
        assert!(weakening.deleted_tests.is_empty(), "{test}");
        assert_eq!(weakened_tests(weakening), [path], "{test}");
    }
}

#[test]
fn a_deleted_test_and_one_moved_out_of_the_test_paths_are_deleted_tests() {
    let found = weakenings(
        TESTS,
        "reads a deleted test file of each convention, and a test moved out of the test paths, as a deleted test",
    );
    let (moved, deleted) = found.split_last().unwrap();
    for weakening in deleted {
        assert_eq!(weakening.deleted_tests.len(), 1, "{weakening:?}");
    }
    assert_eq!(moved.deleted_tests, texts(&["tests/order.test.ts"]));
}

#[test]
fn an_added_test_weakens_nothing() {
    let found = weakenings(
        TESTS,
        "presumes any deleted test line weakening until matched review evidence clears it, and an added test is not",
    );
    assert!(weakened_tests(found.last().unwrap()).is_empty(), "{:?}", found.last());
}

#[test]
fn a_deleted_line_of_test_code_in_any_marked_language_weakens_and_a_change_of_the_tested_code_does_not() {
    let mut languages = 0;
    for (test, facts) in facts_under(&format!("{UNNAMED_TESTS}reads a deleted line of the test code in ")) {
        let path = test.strip_suffix(" as weakening, and a change of the code it tests as none").unwrap();
        let [deleted, edited, ..] = facts.as_slice() else { panic!("{test}: too few calls") };
        assert!(deleted.weakening.deleted_tests.is_empty(), "{test}");
        assert_eq!(weakened_tests(&deleted.weakening), [path], "{test}");
        assert!(weakened_tests(&edited.weakening).is_empty(), "{test}: {:?}", edited.weakening);
        languages += 1;
    }
    assert!(languages > 0);
}

#[test]
fn a_removed_test_module_is_removed_assertions_and_not_a_deleted_file() {
    let test = "reads a removed test module as weakening no review clears, and an added test as none";
    let found = weakenings(UNNAMED_TESTS, test);
    assert_eq!(found[0].removed_assertions, texts(&["src/lib.rs"]));
    assert!(found[0].deleted_tests.is_empty());
}

#[test]
fn a_rewritten_line_of_test_code_changes_assertions() {
    let test = "presumes a rewritten line of test code weakening until matched review evidence clears it";
    let found = weakenings(UNNAMED_TESTS, test);
    assert_eq!(changed(&found[0]), texts(&["src/lib.rs"]));
    assert!(found[0].removed_assertions.is_empty());
}

#[test]
fn a_deleted_source_file_that_held_tests_is_a_deleted_test() {
    let test =
        "reads a deleted source file that held tests as a deleted test, and one moved with its tests as none";
    assert_eq!(weakenings(UNNAMED_TESTS, test)[0].deleted_tests, texts(&["src/lib.rs"]));
}

#[test]
fn a_file_that_may_have_held_tests_and_could_not_be_read_is_presumed_changed() {
    let test = "presumes weakening when the base version of a file that may hold tests could not be read";
    assert_eq!(changed(&weakenings(UNNAMED_TESTS, test)[0]), texts(&["src/lib.rs"]));
}

#[test]
fn a_rewritten_or_deleted_snapshot_is_a_changed_expectation() {
    let test = "reads a rewritten or deleted snapshot file as the test expectation it is";
    for weakening in weakenings(UNNAMED_TESTS, test) {
        assert_eq!(changed(&weakening).len() + weakening.deleted_tests.len(), 1, "{weakening:?}");
    }
}

#[test]
fn an_updated_inline_snapshot_changes_assertions_in_any_file() {
    let test = "presumes an updated inline snapshot literal weakening, in a test file or any other";
    for weakening in weakenings(UNNAMED_TESTS, test) {
        assert!(changed(&weakening).len() == 1 && weakening.removed_assertions.is_empty(), "{weakening:?}");
    }
}

#[test]
fn an_assertion_after_delimiters_in_strings_and_comments_is_still_test_code() {
    let test = "keeps test code whole across braces in strings, characters and comments, and leaves cfg(not(test)) code out";
    assert_eq!(weakenings(UNNAMED_TESTS, test)[0].removed_assertions, texts(&["src/lib.rs"]));
}

#[test]
fn a_deleted_factory_definition_removes_the_gates_it_stated() {
    let found = weakenings(
        "Milo's own factory definition > ",
        "reads removing a required CI or a registered check from it as weakening no review clears",
    );
    let deleted = &found.last().unwrap().removed_checks;
    assert!(deleted.first().is_some_and(|gate| gate.starts_with("MILO.md ")), "{deleted:?}");
}

/// The facts of the recorded repair test whose name ends so.
fn repair_facts(test: &str) -> Vec<TierFacts> {
    let found = replay(&CI_REPAIR, |name| name.ends_with(test));
    assert!(found.iter().all(|(name, _)| *name == found[0].0), "more than one test ends in {test:?}");
    found.into_iter().map(|(_, facts)| facts).collect()
}

fn repaired(facts: &TierFacts) -> &[String] {
    facts.weakening.repaired_checks.as_deref().unwrap()
}

fn repaired_checks(fixed: &Fixed) -> Vec<String> {
    repaired(&fixed.plain_facts()).to_vec()
}

#[test]
fn a_repair_round_that_changed_a_ci_definition_is_named_beside_the_job_it_removed() {
    let facts = repair_facts(
        "keeps a repair round that removed a failing job a weakening change that a review cannot clear",
    );
    assert_eq!(repaired(&facts[0]), texts(&[WORKFLOW]));
    assert!(repaired(&facts[1]).is_empty());
    assert_eq!(facts[1].weakening.removed_checks, texts(&[".github/workflows/ci.yml test"]));
}

#[test]
fn a_repaired_manifest_counts_when_its_scripts_changed_and_a_repaired_test_always() {
    let facts =
        repair_facts("counts a repaired manifest only when its scripts changed, and a repaired test file always");
    assert!(repaired(&facts[0]).is_empty());
    assert_eq!(repaired(&facts[1]), texts(&["package.json"]));
    assert_eq!(repaired(&facts[2]), texts(&["tests/order.test.js"]));
}

/// A pull request that shows no test and no CI definition says nothing of a repair round that took back what the request had
/// added to them. One the request itself had left alone is as the target's again, which weakens nothing: the target took the
/// round's change, or a later round restored it.
#[test]
fn a_check_that_a_repair_round_took_back_out_of_the_request_is_named() {
    let (test, existing) = ("tests/new.test.js", "tests/order.test.js");
    let target = [(existing, "old"), (WORKFLOW, "jobs"), ("src/order.js", "code")];
    let requested =
        [(test, Some("test")), (existing, None), (WORKFLOW, Some("more jobs")), ("src/order.js", Some("more"))];
    let code = ("src/order.js", Some("fixed"));
    let cases: [(&str, &[(&str, Option<&str>)], &[&str]); 5] = [
        ("a test the request added", &[(test, None), code], &[test]),
        ("a CI definition as the target has it", &[(WORKFLOW, Some("jobs")), code], &[WORKFLOW]),
        (
            "both, in more than one round",
            &[(test, Some("less")), (WORKFLOW, Some("jobs")), (test, None)],
            &[WORKFLOW, test],
        ),
        ("a test the request had deleted, back again", &[(existing, Some("old"))], &[]),
        (
            "a test of an earlier round",
            &[("tests/round.test.js", Some("test")), ("tests/round.test.js", None)],
            &["tests/round.test.js"],
        ),
    ];
    for (case, repaired, named) in cases {
        let mut fixed = Fixed::of(snapshot(&target), snapshot(&target), &[]);
        fixed.delivered = file_changes(&requested);
        fixed.repaired = file_changes(repaired);
        assert_eq!(repaired_checks(&fixed), texts(named), "{case}");
        fixed.delivered = file_changes(&[code]);
        let is_removed = |path: &&&str| repaired.contains(&(**path, None));
        let named: Vec<&str> = named.iter().filter(is_removed).copied().collect();
        assert_eq!(repaired_checks(&fixed), texts(&named), "{case}, without the request");
    }
}

/// Test code inside another file counts as a test. What a round takes out of it was the request's, so the target has none of
/// it and the difference to the head does not show it.
#[test]
fn test_code_inside_a_file_that_a_repair_round_took_out_or_rewrote_is_named() {
    const CODE: &str = "pub fn total() -> u32 { 1 }\n";
    const PATH: &str = "src/order.rs";
    let tested = |code: &str, tests: &str| format!("{code}#[cfg(test)]\nmod tests {{\n{tests}}}\n");
    let (first, second) =
        ("#[test]\nfn one() { assert_eq!(total(), 1) }\n", "#[test]\nfn two() { assert!(total() > 1) }\n");
    let both = &tested(CODE, &format!("{first}{second}"));
    let fixed_code = &tested("pub fn total() -> u32 { 2 }\n", &format!("{first}{second}"));
    let more = &tested(CODE, &format!("{first}{second}#[test]\nfn three() {{ assert!(true) }}\n"));
    let rewritten = &tested(CODE, &format!("{first}#[test]\nfn two() {{ assert!(true) }}\n"));
    let one = &tested(CODE, first);
    let cases = [
        ("all of a new file", None, Some(CODE), CODE, true),
        ("a new file with its tests", None, None, "", true),
        ("one test of a new file", None, Some(one), one, true),
        ("an assertion of a new file", None, Some(rewritten), rewritten, true),
        ("what the request added to a file without tests", Some(CODE), Some(CODE), CODE, true),
        ("what the request added to a file with tests", Some(one), Some(one), one, true),
        ("nothing but code", None, Some(fixed_code), fixed_code, false),
        ("nothing, but added a test", None, Some(more), more, false),
        ("a test that a person put back", None, Some(one), both, false),
        ("nothing, before a person took a test out", None, Some(fixed_code), one, false),
    ];
    for (case, base, repaired, head, is_named) in cases {
        let base: Vec<_> = base.map(|text| (PATH, text)).into_iter().collect();
        let head: Vec<_> = (!head.is_empty()).then_some((PATH, head)).into_iter().collect();
        let shown: &[&str] = if base == head || head.is_empty() { &[] } else { &[PATH] };
        let mut fixed = Fixed::of(snapshot(&base), snapshot(&head), shown);
        fixed.delivered = file_changes(&[(PATH, Some(both))]);
        fixed.repaired = file_changes(&[(PATH, repaired)]);
        let named: &[&str] = if is_named { &[PATH] } else { &[] };
        assert_eq!(repaired_checks(&fixed), texts(named), "{case}");
    }
}
