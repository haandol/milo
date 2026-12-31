//! The recorded behaviour of the tier rules for fixed inputs.

use std::sync::LazyLock;

use cstore::PullTierBasis;
use jsjson::{JsStr, Object, Value};
use reviewtier::*;

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/typescript-tiers.json")).unwrap());

fn cases(rule: &str) -> &'static [Value] {
    let cases = RECORDED.member(rule).as_array().unwrap();
    assert!(!cases.is_empty(), "no case of {rule}");
    cases
}

/// The value with every object's keys sorted: judgments compare by content, whatever their order of keys.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(sorted).collect(),
        Value::Object(members) => {
            let mut keys: Vec<&JsStr> = members.keys().collect();
            keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            Value::Object(keys.into_iter().map(|key| (key, sorted(members.member(key)))).collect::<Object>())
        }
        _ => value.clone(),
    }
}

#[test]
fn every_recorded_basis_is_judged_as_recorded() {
    let cases = cases("judgments");
    assert!(cases.len() >= 100, "only {} recorded judgments", cases.len());
    for case in cases {
        let basis: PullTierBasis = jsjson::from_value(case.member("basis").clone()).unwrap();
        let floor: Option<cstore::TierFloor> = jsjson::from_value(case.member("floor").clone()).unwrap();
        let mut judgment = jsjson::to_value(&judge_tier(&basis, floor.as_ref())).unwrap();
        // The caller fixes a judgment to its remote state; the synthesis leaves those fields empty.
        for key in ["headSha", "fingerprint", "at"] {
            judgment.as_object_mut().unwrap().delete(key);
        }
        assert_eq!(sorted(&judgment), sorted(case.member("judgment")), "{:?}", case.member("name"));
    }
}

#[test]
fn every_recorded_path_is_classified_as_recorded() {
    for case in cases("paths") {
        let path = case.member("path").as_js().unwrap().to_str().unwrap();
        let classes = [
            ("test", domain::is_test_path(path)),
            ("ciPipeline", domain::is_ci_pipeline_path(path)),
            ("checkConfiguration", domain::is_check_configuration_path(path)),
            ("documentation", domain::is_documentation_path(path)),
            ("protected", domain::is_protected_path(path)),
            ("sensitive", domain::is_sensitive_path(path)),
        ];
        for (class, belongs) in classes {
            assert_eq!(Some(belongs), case.member(class).as_bool(), "{path}: {class}");
        }
        let categories: Value =
            built_in_fixed_categories(path).into_iter().map(|category| category.as_str()).collect();
        assert_eq!(&categories, case.member("categories"), "{path}");
    }
}

#[test]
fn every_recorded_glob_matches_as_recorded() {
    for case in cases("globs") {
        let [path, pattern, matches] = case.as_array().unwrap() else { panic!("{case:?} is no case") };
        let [path, pattern] = [path, pattern].map(|text| text.as_js().unwrap().to_str().unwrap());
        assert_eq!(Some(domain::matches_path(path, pattern)), matches.as_bool(), "{path} against {pattern}");
    }
}

/// Each recorded text with whether it was accepted.
fn answers(rule: &str) -> impl Iterator<Item = (&'static str, bool)> {
    cases(rule).iter().map(|case| {
        let [text, accepted] = case.as_array().unwrap() else { panic!("{case:?} is no case") };
        (text.as_js().unwrap().to_str().unwrap(), accepted.as_bool().unwrap())
    })
}

#[test]
fn every_recorded_rubric_is_accepted_or_refused_as_recorded() {
    for (text, accepted) in answers("rubrics") {
        let read = jsjson::parse(text).is_ok_and(|value| parse_tier_rubric(&value).is_ok());
        assert_eq!(read, accepted, "{text}");
    }
}

#[test]
fn every_recorded_review_is_accepted_or_refused_as_recorded() {
    for (text, accepted) in answers("reviews") {
        let accepted = accepted && !predates_defect_titles(text);
        assert_eq!(cruntime::validate("pullReview", text.as_bytes()).is_ok(), accepted, "{text}");
    }
}

/// Whether a recorded review states a defect without its title or without whether it is pre-existing. The recording
/// accepts such a review; the contract has since required both.
fn predates_defect_titles(text: &str) -> bool {
    let review = jsjson::parse(text).unwrap_or(Value::Undefined);
    review
        .member("defects")
        .as_array()
        .unwrap_or_default()
        .iter()
        .any(|defect| defect.as_object().is_some_and(|defect| !defect.has("title") || !defect.has("preExisting")))
}
