use std::collections::HashSet;

use factory::parse;
use jsjson::JsStr;

use super::{CASES, without_gates};
use crate::flow::{DEFINITION_PATH, repository_files};
use crate::tree::{items, text};

/// The checks of the repository's definition, which must be one Milo accepts.
fn checks(definition: &str) -> Vec<String> {
    let parsed = parse(definition, cstore::FactoryGoal::Product, |_: &JsStr| None).unwrap();
    let definition = jsjson::to_value(&parsed.definition).unwrap();
    items(definition.member("checks")).iter().map(|check| text(check.member("name"))).collect()
}

#[test]
fn a_push_removes_the_required_check_and_the_pull_request_shows_it() {
    let mut files = repository_files();
    let before = files[DEFINITION_PATH].clone();
    assert_eq!(checks(&before), ["test"]);
    let shown = without_gates(&mut files);
    let after = &files[DEFINITION_PATH];
    assert!(checks(after).is_empty());

    let removed: Vec<_> = before.lines().filter(|line| !after.lines().any(|kept| kept == *line)).collect();
    let patch = shown.patch.unwrap();
    let listed: Vec<_> = patch.lines().skip(1).map(|line| line.strip_prefix('-').unwrap()).collect();
    assert_eq!((listed.len() as f64, &*shown.path), (shown.deletions, DEFINITION_PATH));
    assert!(removed.iter().all(|line| listed.contains(line)), "{patch}");
}

#[test]
fn every_flow_has_a_project_and_a_ticket_of_its_own() {
    let names: HashSet<_> = CASES.iter().map(|case| case.name).collect();
    let teams: HashSet<_> = CASES.iter().map(|case| case.team).collect();
    assert_eq!((names.len(), teams.len()), (CASES.len(), CASES.len()));
}
