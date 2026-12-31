//! What moves the basis that a decision was drafted on.

use jsjson::Value;
use records::Entry;
use requests::relevant_decision_basis;

use crate::support::{Harness, recorded_case};

/// The basis of the recorded case's request in its project.
async fn project_basis(name: &str) -> Option<String> {
    let case = recorded_case(name);
    let harness = Harness::before(case).await?;
    let project = Entry::<cstore::Project>::read(case.args.member("project").to_json().into()).expect("a project");
    let basis = harness.context.basis(&harness.ctx, &project.value, case.args.object("request")).await;
    Some(basis.expect("a basis"))
}

/// What of the recorded case's analysis its decisions rest on.
fn relevant(name: &str) -> Option<Value> {
    let args = &recorded_case(name).args;
    relevant_decision_basis(args.object("request").expect("a request"), args.object("ontology"))
}

#[tokio::test]
async fn a_split_plan_counts_in_the_basis() {
    assert!(relevant("basis: stored").is_some());
    let Some(stored) = project_basis("project basis: stored").await else { return };
    assert_ne!(project_basis("project basis: split").await, Some(stored));
}

#[tokio::test]
async fn newly_unknown_coverage_is_not_unchanged_meaning() {
    assert_eq!(relevant("basis: unknown coverage"), None);
    let Some(stored) = project_basis("project basis: stored").await else { return };
    assert_ne!(project_basis("project basis: unknown coverage").await, Some(stored));
}

#[tokio::test]
async fn only_the_selected_meaning_moves_the_basis() {
    let Some(adopted) = project_basis("disjoint basis: adopted").await else { return };
    assert_eq!(project_basis("disjoint basis: unrelated change").await.as_ref(), Some(&adopted));
    assert_ne!(project_basis("disjoint basis: relevant change").await, Some(adopted));
}
