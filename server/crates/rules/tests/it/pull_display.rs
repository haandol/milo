use cstore::{Pull, PullMergeState, RemotePull, RemotePullState};
use jsjson::{Object, Value, obj};
use rules::pull_display::*;

use crate::support::{cases, recorded, text_or_none};

/// Two states the recording gives a record, which the contract does not have. The rules only tell `outcome_unknown`
/// from every other state, so a state of the contract stands in for them, in the input and in what is expected.
const OTHER_STATES: [&str; 2] = ["failed", "conflicted"];

fn head_record(value: &Value) -> Value {
    let Value::Object(record) = value else { return value.clone() };
    let other = OTHER_STATES.iter().any(|state| record.string("state") == Some((*state).as_ref()));
    if other { record.clone().with("state", "unresolved").into() } else { value.clone() }
}

/// A recorded part of a pull request as the store's type, its other members those of an open one.
fn pull_of(recorded: &Value) -> Pull {
    let recorded = recorded.as_object().expect("a pull request");
    let open = Pull::new(PullMergeState::NotRequested, RemotePull::new(RemotePullState::Open));
    let Ok(Value::Object(mut pull)) = jsjson::to_value(&open) else { panic!("a pull request is no object") };
    pull.object_mut("remote").expect("a remote").set("headSha", recorded.member("remote").member("headSha"));
    for name in ["ciRepair", "landing"] {
        pull.set(name, head_record(recorded.member(name)));
    }
    pull.set("mergedBy", recorded.member("mergedBy"));
    jsjson::from_value(pull.into()).expect("a pull record")
}

/// Asserts that the record is the expected one of the head, and that it reads back as expected.
#[track_caller]
fn assert_head_record(got: Option<HeadRecord<'_>>, head_sha: &str, case: &Object, name: &str) {
    let got_json =
        got.map(|got| obj! { "headSha" => head_sha, "reason" => got.reason, "state" => got.state.as_str() });
    let context = format!("{}: {name}", case.text("name"));
    assert_eq!(Value::or_null(got_json), head_record(case.member(name)), "{context}");
    let reading_back = got.is_some_and(|record| record.reading_back());
    assert_eq!(Some(reading_back), case.member("readingBack").member(name).as_bool(), "{context} reading back");
}

#[test]
fn a_head_record_is_the_current_heads_and_reads_back_only_while_its_outcome_is_unknown() {
    for case in cases(&recorded("pulls.json"), "heads") {
        let pull = pull_of(case.member("pull"));
        assert_head_record(ci_repair(&pull), &pull.remote.head_sha, &case, "ciRepair");
        assert_head_record(landing(&pull), &pull.remote.head_sha, &case, "landing");
    }
}

#[test]
fn a_persons_merge_reads_against_the_tiers_approvals_and_milos_or_an_unattributed_one_as_none() {
    for case in cases(&recorded("pulls.json"), "merges") {
        let expected = text_or_none(case.member("personMerge"));
        assert_eq!(person_merge(&pull_of(case.member("pull"))), expected, "{}", case.text("name"));
    }
}
