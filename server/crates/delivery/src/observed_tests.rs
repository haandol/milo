//! What a read of a pull request leaves on Milo's record of it.

use cstore::{
    CiCheck, CiCheckStatus, Importance, Nullable, PerspectiveResult, Pull, PullMergeState, PullTierBasis,
    PullTierJudgment, PullTierJudgmentPerspectives, PullTierJudgmentStatus, PullTierLabel, RemotePull,
    RemotePullState, TierFacts, TierFactsBoundaries,
};
use jsjson::{Object, Value, to_value};
use records::Entry;

use crate::fixtures::{cases, read};
use crate::observed::{ended_merge, observed_pull, remote_value, reviewed_pull, set_merge_state};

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
