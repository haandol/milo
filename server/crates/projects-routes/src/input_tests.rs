use cstore::Role;
use jsjson::{Object, Value, obj, parse_bytes};
use projects::ReviewerInput;

use crate::agent::makes_administrator;
use crate::input::{MemberChange, after_id, after_number, reviewer_input};

/// Compares what each recorded case of the body or query is read as, null for one that is refused.
fn assert_read(name: &str, read: impl Fn(&Value) -> Option<Object>) {
    let recording = include_bytes!("../../routes/testdata/typescript-input.json");
    let cases = parse_bytes(recording).expect("the recording");
    let cases =
        cases.as_array().expect("a list of cases").iter().filter(|case| case.member("schema") == &name.into());
    let cases: Vec<_> = cases.collect();
    assert!(!cases.is_empty(), "no recorded case of {name}");
    for case in cases {
        let read = read(case.member("input"));
        assert_eq!(&Value::or_null(read), case.member("output"), "{case:?}");
    }
}

#[test]
fn the_bodies_are_read_as_recorded() {
    let reviewer = |ReviewerInput { identity, commit_emails }| -> Object {
        obj! { "identity" => Value::or_null(identity), "commitEmails" => commit_emails }
    };
    assert_read("reviewer", |body| reviewer_input(body).ok().map(reviewer));

    let member = |change: MemberChange| -> Object {
        let role = obj! { "role" => Value::or_null(change.role.map(Role::as_str)) };
        change.domain_expert.into_iter().fold(role, |member, is_expert| member.with("domainExpert", is_expert))
    };
    assert_read("member", |body| MemberChange::read(body).ok().map(member));
    assert_read("admin", |body| makes_administrator(body).then(|| obj! { "role" => "admin" }));
}

#[test]
fn where_a_page_starts_is_read_as_recorded() {
    let query = |query: &Value| query.as_object().expect("a query").clone();
    assert_read("count", |after| after_number(&query(after)).ok().map(|after| obj! { "after" => after }));
    assert_read("cursor", |after| after_id(&query(after)).ok().map(|after| obj! { "after" => after }));
}
