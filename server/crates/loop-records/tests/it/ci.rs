use cstore::Pull;
use jsjson::{Object, Value, obj};
use loop_records::ci_passed_first;
use store::Kind;

use crate::support::{CALLS, records_before};

/// A pull request merged at the head `first`, the only one Milo published, with the CI `test` and `lint` passed on it.
fn merged() -> Object {
    let mut records = records_before(CALLS.find("", "observe", 0)).into_iter();
    let (_, mut pull) = records.find(|(kind, _)| *kind == Kind::Pulls).expect("a pull request");
    pull.set("publishedHeadSha", "first").set("publishedHeads", ["first"]);
    pull.object_mut("remote").expect("a remote").set("headSha", "first").set("checks", checks(&[]));
    pull
}

/// Both checks passed on the first head, with these members of `lint` in place of its own.
fn checks(of_lint: &[(&str, Value)]) -> [Object; 2] {
    let passed = |name: &str| {
        obj! {
            "name" => name, "headSha" => "first", "baseSha" => "base", "status" => "passed", "trusted" => true,
            "enforced" => true,
        }
    };
    let mut lint = passed("lint");
    lint.extend(of_lint.iter().map(|(member, value)| (*member, value.clone())));
    [passed("test"), lint]
}

fn passed_first(pull: Object, required: &[&str]) -> Option<bool> {
    let required: Vec<String> = required.iter().map(ToString::to_string).collect();
    ci_passed_first(&jsjson::from_value::<Pull>(pull.into()).expect("a pull request"), &required)
}

#[test]
fn ci_passed_first_when_the_only_head_milo_published_was_merged_with_every_required_check_passed() {
    assert_eq!(passed_first(merged(), &["test", "lint"]), Some(true));
    // An earlier record names only the last head it published.
    assert_eq!(passed_first(merged().with("publishedHeads", Value::Undefined), &["test"]), Some(true));
}

#[test]
fn ci_did_not_pass_first_when_milo_ran_it_again_or_repaired_it() {
    for member in ["ciReruns", "ciRepairs"] {
        assert_eq!(passed_first(merged().with(member, ["first"]), &["test"]), Some(false), "{member}");
        let none: [&str; 0] = [];
        assert_eq!(passed_first(merged().with(member, none), &["test"]), Some(true), "{member}");
    }
}

#[test]
fn whether_ci_passed_first_is_unknown_without_the_evidence() {
    let with_lint = |member, value| {
        let mut pull = merged();
        pull.object_mut("remote").expect("a remote").set("checks", checks(&[(member, value)]));
        pull
    };
    let rows = [
        ("a check that failed", with_lint("status", "failed".into())),
        ("an untrusted check", with_lint("trusted", false.into())),
        ("a check of another head", with_lint("headSha", "second".into())),
        ("a check that is missing", with_lint("name", "other".into())),
        ("a second head", merged().with("publishedHeads", ["first", "second"])),
        ("a person's commit merged", merged().with("publishedHeads", ["earlier"])),
        (
            "no head published",
            merged().with("publishedHeads", Value::Undefined).with("publishedHeadSha", Value::Null),
        ),
    ];
    for (name, pull) in rows {
        assert_eq!(passed_first(pull, &["test", "lint"]), None, "{name}");
    }
    assert_eq!(passed_first(merged(), &[]), None, "no required CI");
}
