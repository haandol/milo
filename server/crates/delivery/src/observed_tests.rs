//! What a read of a pull request leaves on Milo's record of it.

use cstore::{
    CiCheck, CiCheckStatus, Importance, Nullable, PerspectiveResult, Pull, PullMergeState, PullTierBasis,
    PullTierJudgment, PullTierJudgmentPerspectives, PullTierJudgmentStatus, PullTierLabel, RemotePull,
    RemotePullState, TierFacts, TierFactsBoundaries,
};
use jsjson::{Object, Value, arr, obj, to_value};
use records::Entry;

use crate::fixtures::{cases, read};
use crate::observed::{FLAKY_LEFT, ended_merge, observed_pull, remote_value, reviewed_pull, set_merge_state};

/// The recorded pull request with values a record may hold where the recording has stand-ins: for a judgment, its basis and
/// a merge state that a read keeps.
fn pull(case: &Object, key: &str) -> Object {
    let result = || PerspectiveResult::new(Importance::Low);
    let perspectives = PullTierJudgmentPerspectives::new(result(), result(), result(), result());
    let judgment =
        PullTierJudgment::new(PullTierLabel::Low, perspectives, PullTierJudgmentStatus::Judged, PullTierLabel::Low);
    let basis = PullTierBasis::new(TierFacts::new(TierFactsBoundaries::new(Importance::Low)));

    let mut pull = case.object(key).expect("a pull request").clone();
    for (key, whole) in [("tierJudgment", to_value(&judgment)), ("tierBasis", to_value(&basis))] {
        if pull.truthy(key) {
            pull.set(key, whole.expect("a whole value"));
        }
    }
    if pull.text("mergeState") == "ready" {
        pull.set("mergeState", PullMergeState::CiWaiting.as_str());
    }
    pull
}

/// A judgment, its basis and passed checks belong to one head and target, and an ended pull request keeps no reason Milo
/// waited.
#[test]
fn a_read_records_what_the_provider_shows() {
    for case in cases("observed") {
        let current: Entry<Pull> = Entry::read(pull(case, "current").to_json().into()).expect("a pull request");
        let observed = observed_pull(&current, &read(case.member("remote")));
        let mut wanted = pull(case, "observed");
        // In the order of members in which Milo writes a pull request.
        wanted.set("remote", remote_value(&read(wanted.member("remote"))));
        assert_eq!(observed, wanted, "{}", case.text("name"));
    }
}

/// The check `test` is flaky on the head. The mark that says so goes once it passes; one with any other reason stays.
#[test]
fn a_read_that_shows_flaky_ci_passed_withdraws_what_left_it_to_people() {
    use CiCheckStatus::{Failed, Passed};
    let case = cases("observed").next().expect("a recorded read");
    let recorded = pull(case, "current");
    let mut remote: RemotePull = read(recorded.member("remote"));
    let head = remote.head_sha.clone();
    let flaky = obj! { "name" => "test", "headSha" => &head, "first" => "failed", "rerun" => "passed", "at" => 1 };
    // As GitHub shows the checks of a pull request that is not mergeable yet: without a base.
    let check = |name: &str, status, is_enforced| CiCheck {
        name: name.to_owned(),
        head_sha: head.clone(),
        trusted: is_enforced,
        enforced: is_enforced,
        ..CiCheck::new(status)
    };
    let (passed, failed) = (check("test", Passed, true), check("test", Failed, true));
    let [failed_namesake, passed_namesake] = [Failed, Passed].map(|status| check("test", status, false));
    let other = check("lint", Failed, true);
    for (reason, checks, is_left) in [
        (FLAKY_LEFT, vec![&failed], true),
        (FLAKY_LEFT, vec![&passed], false),
        (FLAKY_LEFT, vec![&passed, &failed_namesake], false),
        (FLAKY_LEFT, vec![&failed, &passed_namesake], true),
        (FLAKY_LEFT, vec![&passed, &other], false),
        ("a round crossed its isolation", vec![&passed], true),
    ] {
        let left = obj! { "headSha" => &head, "state" => "unresolved", "reason" => reason };
        let record = recorded.clone().with("ciRepair", &left).with("ciFlaky", arr![&flaky]);
        let current: Entry<Pull> = Entry::read(record.to_json().into()).expect("a pull request");
        remote.checks = checks.into_iter().cloned().collect();
        let wanted = if is_left { left.into() } else { Value::Null };
        let observed = observed_pull(&current, &remote);
        assert_eq!(observed.member("ciRepair"), &wanted, "{reason}: {:?}", remote.checks);
    }
}

#[test]
fn an_ended_pull_request_keeps_no_merge_reason() {
    for case in cases("ended") {
        let remote: RemotePull = read(case.member("remote"));
        let merge = ended_merge(remote.state).map(|state| {
            let mut merge = Object::new();
            set_merge_state(&mut merge, state);
            merge
        });
        assert_eq!(Value::or_null(merge), *case.member("merge"), "{}", remote.state.as_str());
    }
}

/// A review runtime receives the pull request without the protection's approval count and the checks' execution
/// identities.
#[test]
fn a_reviewed_pull_request_leaves_out_the_facts_of_a_merge() {
    let check = CiCheck { name: "test".to_owned(), ..CiCheck::new(CiCheckStatus::Failed) };
    let checked = |execution| CiCheck { execution, ..check.clone() };
    let remote = RemotePull {
        remote_id: "1".to_owned(),
        head_sha: "head".to_owned(),
        required_approvals: Nullable::Value(2.0),
        checks: vec![checked(Nullable::Value("build-1".to_owned()))],
        ..RemotePull::new(RemotePullState::Open)
    };
    let wanted = RemotePull {
        required_approvals: Nullable::Absent,
        checks: vec![checked(Nullable::Absent)],
        ..remote.clone()
    };
    assert_eq!(reviewed_pull(&remote), wanted);
}
