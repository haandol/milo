//! When a tier rubric may be validated and activated, and what one is drafted from.

use std::collections::HashMap;
use std::sync::LazyLock;

use cstore::Example;
use domain::{Code, code_of};
use jsjson::Value;
use review_domain::*;

use crate::support::{cases, read};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/rules.json")).unwrap());

fn name(case: &Value) -> &str {
    case.member("name").as_js().unwrap().to_str().unwrap()
}

fn record(case: &Value) -> UnderTierRecord {
    let record = case.member("record");
    UnderTierRecord { cases: read(record.member("cases")), contents: read(record.member("contents")) }
}

#[test]
fn a_rubric_has_the_recorded_content_whatever_the_order_of_its_keys_and_lists() {
    let mut contents = HashMap::new();
    for case in cases(&RECORDED, "rubricContents") {
        let content = rubric_content(case.member("rubric"));
        assert_eq!(content, read::<String>(case.member("content")), "{}", name(case));
        contents.insert(name(case), content);
    }
    assert_eq!(contents["rubric"], contents["reordered rubric"]);
    assert_eq!(contents["lanes in one order"], contents["lanes in another order"]);
    assert_eq!(rubric_content(&Value::Undefined), contents["null"]);
}

#[test]
fn a_revision_cannot_be_activated_for_the_recorded_reasons() {
    for case in cases(&RECORDED, "activation") {
        let problems = activation_problems(case.member("policy").as_object().unwrap(), &record(case));
        assert_eq!(problems, read::<Vec<String>>(case.member("problems")), "{}", name(case));
    }
}

#[test]
fn a_validation_is_refused_for_a_barred_revision_or_a_missing_case() {
    for case in cases(&RECORDED, "revalidations") {
        let example_ids: Vec<String> = read(case.member("exampleIds"));
        let answer = revalidation(case.member("policy").as_object().unwrap(), &example_ids, &record(case));
        let code: Option<String> = read(case.member("code"));
        let refusal = code.map(|code| Code::parse(&code).unwrap());
        assert_eq!(answer.err().map(|error| code_of(&error)), refusal, "{}", name(case));
    }
}

/// The drafts whose recorded change type is cut inside a surrogate pair: the contract's text holds one U+FFFD where the
/// recording holds the half.
const CUT_INSIDE_A_PAIR: [&str; 1] = ["long explanations"];

#[test]
fn a_rubric_is_drafted_from_marked_examples_as_recorded() {
    let mut cut = Vec::new();
    for case in cases(&RECORDED, "derived") {
        let examples: Vec<Example> = read(case.member("examples"));
        let boundaries_of = |example: &Example| {
            let boundaries = case.member("boundaries").member(&example.id);
            Boundaries {
                contexts: read(boundaries.member("contexts")),
                unmapped: read(boundaries.member("unmapped")),
            }
        };
        let derived = derive_rubric(&examples, case.member("ontology").as_bool().unwrap(), boundaries_of);
        if case.member("failed").truthy() {
            assert_eq!(derived.err().map(|error| code_of(&error)), Some(Code::InvalidInput), "{}", name(case));
            continue;
        }
        let derived = derived.unwrap();
        for (index, lane) in derived.rubric.fast_lanes.iter().enumerate() {
            let recorded = &case.member("rubric").member("fastLanes").as_array().unwrap()[index];
            let change_type = recorded.member("changeType").as_js().unwrap();
            assert_eq!(lane.change_type, change_type.well_formed(), "{}", name(case));
            if change_type.has_lone_surrogate() {
                cut.push(name(case));
            }
        }
        assert_eq!(derived.rubric, read(case.member("rubric")), "{}", name(case));
        assert_eq!(derived.rationale, read::<String>(case.member("rationale")), "{}", name(case));
    }
    assert_eq!(cut, CUT_INSIDE_A_PAIR);
}
