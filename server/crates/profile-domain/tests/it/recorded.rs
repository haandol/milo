//! `testdata/profile-domain.json` holds what the recorded server made of definitions, files and texts.

use std::sync::LazyLock;

use cruntime::RuntimeSnapshotFile;
use cstore::FactoryGoal;
use jsjson::{JsStr, Value};
use profile_domain::{
    canonical, content_digest, definition_text, factory_candidate, is_secret_shaped, parse_definition,
};
use serde::de::DeserializeOwned;

static RECORDED: LazyLock<Value> = LazyLock::new(|| {
    jsjson::parse(include_str!("../../testdata/profile-domain.json")).expect("the recording is JSON")
});

fn cases(kind: &str) -> &'static [Value] {
    let cases = RECORDED.member(kind).as_array().expect("a list of cases");
    assert!(!cases.is_empty());
    cases
}

fn text<'a>(case: &'a Value, member: &str) -> &'a JsStr {
    case.member(member).as_js().expect("a text")
}

fn decode<T: DeserializeOwned>(value: &Value) -> T {
    jsjson::from_value(value.clone()).expect("the recording decodes")
}

#[test]
fn canonical_json_is_as_recorded() {
    for case in cases("canonicals") {
        assert_eq!(text(case, "canonical"), canonical(case.member("value")).as_str());
    }
}

#[test]
fn digests_of_definitions_are_as_recorded() {
    for case in cases("digests") {
        assert_eq!(text(case, "digest"), content_digest(text(case, "text")).as_str());
    }
}

#[test]
fn texts_of_definition_files_are_read_as_recorded() {
    for case in cases("texts") {
        let file: RuntimeSnapshotFile = decode(case.member("file"));
        let expected = case.member("text").as_js().map(JsStr::well_formed);
        assert_eq!(definition_text(&file), expected, "{case:?}");
    }
}

#[test]
fn secret_shaped_texts_are_told_as_recorded() {
    for case in cases("secrets") {
        let text = text(case, "text").well_formed();
        assert_eq!(Some(is_secret_shaped(&text)), case.member("shaped").as_bool(), "{text}");
    }
}

#[test]
fn candidates_of_definitions_are_as_recorded() {
    for case in cases("candidates") {
        let candidate = factory_candidate(
            &decode(case.member("active")),
            &decode(case.member("definition")),
            text(case, "body"),
            decode(case.member("source")),
        );
        let written = jsjson::to_value(&candidate).unwrap();
        assert_eq!(canonical(&written), canonical(case.member("candidate")));
        assert_eq!(canonical(written.member("factory")), canonical(case.member("settings")));
    }
}

#[test]
fn a_definition_is_judged_with_its_body_as_a_template() {
    let valid =
        parse_definition("---\nname: Orders\n---\nWork on {{ issue.title }}.\n", FactoryGoal::Product).unwrap();
    assert_eq!(valid.definition.name.get().map(String::as_str), Some("Orders"));
    assert_eq!(valid.body, "Work on {{ issue.title }}.");
    let body = "Work on {{ secrets.token }}.";
    let problems = parse_definition(body, FactoryGoal::Product).unwrap_err();
    assert_eq!(problems, [liquid::template_problem(body).expect("a body that reads an unknown name")]);
}
