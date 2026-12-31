//! Which writes are unclear, may be settled and are read back.

use std::collections::HashMap;

use cstore::{Operation, OperationKind, OperationState, Pull};
use jsjson::{Object, Value, obj};

use crate::fixtures::{cases, read, recorded};
use crate::writes::{recorded_heads, stopped_write, unsettled_commit, unsettled_merges, unsettled_writes};

fn operations() -> Vec<Operation> {
    read(recorded("operations"))
}

fn operations_by_id() -> HashMap<String, Operation> {
    operations().into_iter().map(|operation| (operation.id.clone(), operation)).collect()
}

fn pulls_by_name() -> HashMap<String, Pull> {
    cases("pulls").map(|case| (case.text("name"), read(case.member("pull")))).collect()
}

fn now() -> i64 {
    read(recorded("now"))
}

/// A commit whose outcome is unclear is read again until an invocation that could still send it has surely ended, and an
/// administrator's settlement is its outcome.
#[test]
fn an_unclear_commit_is_read_back_once_nothing_can_still_send_it() {
    let (operations, pulls) = (operations_by_id(), pulls_by_name());
    for case in cases("commits") {
        let pull = case.text("pull");
        assert!(pull == "no pull" || pulls.contains_key(&pull), "an unknown pull request {pull}");
        let unsettled = unsettled_commit(&operations[&case.text("operation")], pulls.get(&pull), now());
        assert_eq!(Some(unsettled), case.bool("unsettled"), "{case:?}");
    }
}

#[test]
fn a_write_is_stopped_once_nothing_can_still_send_it() {
    let operations = operations_by_id();
    for case in cases("stopped") {
        let stopped = stopped_write(&operations[&case.text("operation")], now());
        assert_eq!(Some(stopped), case.bool("stopped"), "{case:?}");
    }
}

#[test]
fn a_pull_request_without_a_list_of_heads_has_its_one_published_head() {
    let pulls = pulls_by_name();
    for case in cases("heads") {
        let heads: Vec<String> = read(case.member("heads"));
        assert_eq!(recorded_heads(&pulls[&case.text("name")]), heads, "{case:?}");
    }
}

#[test]
fn the_unclear_writes_that_carry_a_commit_are_shown() {
    let shown: Vec<Value> = unsettled_writes(&operations()).into_iter().map(Value::from).collect();
    assert_eq!(Value::from(shown), *recorded("unsettled"));
    assert_eq!(unsettled_writes([]), Vec::<Object>::new());
}

#[test]
fn the_unclear_merges_are_shown_as_the_writes_are() {
    let operations = operations();
    let is_unclear = |state| matches!(state, OperationState::Sent | OperationState::Unknown);
    let merges =
        operations.iter().filter(|receipt| receipt.kind == OperationKind::Merge && is_unclear(receipt.state));
    let wanted = merges.map(|receipt| {
        obj! {
            "id" => &receipt.id,
            "kind" => "merge",
            "targetId" => &receipt.target_id,
            "state" => receipt.state.as_str(),
            "revision" => receipt.revision,
            "updatedAt" => receipt.updated_at,
        }
    });
    let wanted: Vec<Object> = wanted.collect();
    assert_eq!(wanted.len(), 2, "a sent and an unknown merge");
    assert_eq!(unsettled_merges(&operations), wanted);
    assert_eq!(unsettled_merges([]), Vec::<Object>::new());
}
