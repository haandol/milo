//! Every recorded judgment's facts are read as recorded.

use std::sync::LazyLock;

use cstore::{DiffFile, FileKind, FixedCategory, TierFacts, TierFactsFixed, TierRubric, TierRubricExtraHigh};
use indexmap::IndexMap;
use jsjson::Value;

use crate::support::{Fixed, cases, snapshot, sorted, texts, with_readers};

pub static TIER_RULES: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/facts.review-tier-rules.json")).unwrap());
pub static CI_REPAIR: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/facts.ci-repair.json")).unwrap());

/// Replays the recorded calls of one test of the tier rules.
pub fn facts_of(test: &str) -> Vec<TierFacts> {
    replay(&TIER_RULES, |name| name == test).into_iter().map(|(_, facts)| facts).collect()
}

/// Replays the recorded calls of every test of the tier rules whose name starts with the prefix, by the rest of its name.
pub fn facts_under(prefix: &str) -> IndexMap<&'static str, Vec<TierFacts>> {
    let mut found = IndexMap::<&str, Vec<TierFacts>>::new();
    for (name, facts) in replay(&TIER_RULES, |name| name.starts_with(prefix)) {
        found.entry(&name[prefix.len()..]).or_default().push(facts);
    }
    found
}

/// Reads the facts of every recorded call whose test name `matches`, checks that they are the recorded ones and answers
/// them with the test names, in call order.
pub fn replay(recording: &'static Value, matches: impl Fn(&str) -> bool) -> Vec<(&'static str, TierFacts)> {
    let mut found = Vec::new();
    for call in cases(recording, "calls") {
        let test = call.member("test").as_js().unwrap().to_str().unwrap();
        if !matches(test) {
            continue;
        }
        let facts = with_readers(recording, |readers| Fixed::read(call.member("input")).facts(readers));
        let value = jsjson::to_value(&facts).unwrap();
        assert_eq!(sorted(&value), sorted(call.member("output")), "{test}");
        found.push((test, facts));
    }
    assert!(!found.is_empty(), "no recorded call matches");
    found
}

#[test]
fn the_facts_of_every_recorded_tier_judgment_are_the_recorded_ones() {
    assert_eq!(replay(&TIER_RULES, |_| true).len(), 381);
}

#[test]
fn the_facts_of_every_recorded_repair_round_are_the_recorded_ones() {
    assert_eq!(replay(&CI_REPAIR, |_| true).len(), 6);
}

#[test]
fn the_added_test_files_are_named_with_their_lines() {
    let facts = facts_of(
        "test files a change adds > names the added test files and their lines, but not changed tests, renamed ones or check configuration",
    );
    let added = facts[0].added_tests.as_ref().unwrap();
    assert_eq!((added.paths.as_slice(), added.lines), (&texts(&["tests/lookup.test.ts"])[..], 2.0));
}

/// The size bounds leave it out; the locations that raise a change do not.
#[test]
fn an_added_test_file_is_at_its_fixed_location_and_in_the_escalation_of_the_rubric() {
    let source = ("src/fee.ts", "export const fee = 1");
    let tests = ["src/auth/fee.test.ts", "live/fee.test.ts", "billing/fee.test.ts", "tests/fee.test.ts"];
    let head: Vec<_> = tests.iter().map(|path| (*path, "test('fee', () => {})")).chain([source]).collect();
    let mut change = Fixed::of(snapshot(&[source]), snapshot(&head), &tests);
    let mut rubric = TierRubric::default();
    rubric.fixed_paths.infrastructure = texts(&["live/**"]);
    rubric.extra_high = vec![TierRubricExtraHigh { name: "billing".to_owned(), paths: texts(&["billing/**"]) }];
    change.rubric = Some(rubric);

    let facts = change.plain_facts();
    assert_eq!(facts.added_tests.expect("the added tests").paths, tests);
    let fixed = |category, path| TierFactsFixed { category, paths: texts(&[path]) };
    let expected = [fixed(FixedCategory::Permissions, tests[0]), fixed(FixedCategory::Infrastructure, tests[1])];
    assert_eq!(facts.fixed, expected);
    let escalated: Vec<_> = facts.extra_high.iter().map(|item| (item.name.as_str(), &item.paths[..])).collect();
    assert_eq!(escalated, [("billing", &texts(&tests[2..3])[..])]);
}

#[test]
fn changing_the_factory_definition_is_a_fixed_instruction_and_ci_change() {
    let facts = facts_of(
        "Milo's own factory definition > is a built-in execution-instruction and CI location, so changing it is high under any rubric",
    );
    let categories: Vec<FixedCategory> = facts[0].fixed.iter().map(|fixed| fixed.category).collect();
    assert!(categories.contains(&FixedCategory::Instructions), "{categories:?}");
    assert!(categories.contains(&FixedCategory::Ci), "{categories:?}");
}

#[test]
fn the_rubric_and_the_prepared_harness_name_fixed_locations() {
    let facts = facts_of(
        "fixed escalation > applies the locations the rubric and the adopted harness name, and what the review found",
    );
    let fixed = |category, path| vec![TierFactsFixed { category, paths: texts(&[path]) }];
    assert_eq!(facts[0].fixed, fixed(FixedCategory::Policy, "ops/merge.cfg"));
    assert_eq!(facts[1].fixed, fixed(FixedCategory::Instructions, "docs/run.md"));
}

/// Git allows a line separator in a name, and a change of such a file is one at its location all the same.
#[test]
fn a_line_separator_in_a_name_hides_no_change_from_a_location_or_credentials() {
    let test = "fixed escalation > applies the locations the rubric and the adopted harness name, and what the review found";
    let call = cases(&TIER_RULES, "calls").iter().find(|call| call.member("test").as_js().unwrap() == test);
    let mut input = Fixed::read(call.unwrap().member("input"));
    let rubric = input.rubric.as_mut().unwrap();
    rubric.fixed_paths.infrastructure = texts(&["live/**"]);
    rubric.extra_high = vec![TierRubricExtraHigh { name: "billing".to_owned(), paths: texts(&["billing/**"]) }];
    let paths = texts(&["live/a\u{2028}b.yaml", "billing/\u{2029}/fee.ts", "certs/a\u{2028}b.pem"]);
    let changed = input.remote.files[0].clone();
    input.remote.files = paths.iter().map(|path| DiffFile { path: path.clone(), ..changed.clone() }).collect();

    let facts = with_readers(&TIER_RULES, |readers| input.facts(readers));

    let at = |category| facts.fixed.iter().find(|fixed| fixed.category == category).map(|fixed| &fixed.paths[..]);
    assert_eq!(at(FixedCategory::Infrastructure), Some(&paths[..1]));
    assert_eq!(at(FixedCategory::Permissions), Some(&paths[2..]));
    let touched: Vec<_> = facts.extra_high.iter().map(|item| (item.name.as_str(), &item.paths[..])).collect();
    assert_eq!(touched, [("billing", &paths[1..2])]);
}

#[test]
fn facts_are_complete_only_when_the_diff_and_both_snapshots_were_read_completely() {
    let facts = facts_of(
        "tier synthesis > leaves the diff-based perspectives unknown when the diff or a snapshot was not read completely",
    );
    let complete: Vec<bool> = facts.iter().map(|facts| facts.complete).collect();
    assert!(complete.len() > 1 && complete[0] && !complete[1..].contains(&true), "{complete:?}");
}

#[test]
fn facts_of_an_unread_change_carry_the_reason() {
    let facts = facts_of(
        "tier synthesis > leaves the diff-based perspectives unknown with the reason when the snapshots could not be read",
    );
    assert!(!facts[0].complete);
    assert_eq!(facts[0].unread.as_deref(), Some("변경 조회에 실패했습니다."));
}

#[test]
fn added_and_deleted_lines_are_counted_and_a_change_without_a_text_diff_is_kept_apart() {
    let facts = facts_of(
        "line counts and special changes > counts added plus deleted lines and keeps a rename, binary or generated file a separate characteristic",
    );
    assert_eq!(facts[0].lines, 3.0);
    for facts in &facts[1..] {
        assert!(facts.lines == 0.0 && facts.special.len() == 1, "{} lines, {:?}", facts.lines, facts.special);
        assert_ne!(facts.special[0].kind, FileKind::Text);
    }
}
