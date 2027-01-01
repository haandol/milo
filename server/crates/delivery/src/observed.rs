//! What a read of a pull request leaves on Milo's record of it.

use cstore::{CiCheck, CiCheckStatus, Nullable, Pull, PullMergeState, RemotePull, RemotePullState};
use jsjson::{Object, Value, arr, obj};
use records::{Entry, string_list, unique};

/// How many flaky CI records a pull request keeps, the latest ones.
const FLAKY_KEPT: usize = 20;

/// Why failing required CI is left to people while every failing check is flaky on the head: its results disagreed
/// there, so a repair round would have no failure of the change to fix.
pub const FLAKY_LEFT: &str = "같은 head에서 결과가 엇갈린 흔들리는 필수 CI가 실패해 수정 라운드를 열지 않고 사람에게 남깁니다. 다시 실행하거나 고쳐야 합니다.";

/// The JSON of the pull request as Milo's record keeps it.
pub(crate) fn remote_value(remote: &RemotePull) -> Value {
    jsjson::to_value(remote).expect("a pull request has a JSON form")
}

/// The merge state of Milo's record of a pull request the provider shows ended, as every read records it: merged whoever
/// merged it, or not requested once closed without a merge. Its record then keeps no merge reasons: an ended pull request
/// shows no reason Milo waits for, stops on or resumes it any more; who merged it and against which approvals stays in
/// its merge record (`mergedBy`). None while it is open.
pub(crate) fn ended_merge(state: RemotePullState) -> Option<PullMergeState> {
    match state {
        RemotePullState::Merged => Some(PullMergeState::Merged),
        RemotePullState::Closed => Some(PullMergeState::NotRequested),
        RemotePullState::Open => None,
    }
}

/// Milo's record of a pull request once the provider shows it as `remote`, as a refresh records it.
///
/// A tier judgment and its basis belong to one head and target, development checks to the head they ran on, and the merge
/// state follows what the provider shows. The mark that leaves flaky CI of the head to people is withdrawn once the read
/// shows that CI passed (see [`has_passed_again`]): a pass that merges the pull request then never reaches landing, which
/// keeps that mark otherwise. An ended pull request keeps no reason Milo waited or did not merge (see [`ended_merge`]); one
/// read closed again keeps what its record shows, as tier processing recorded it; and one a person reopened starts again
/// without the reason it was not open, as a pull request Milo just published does, until its tier processing records anew.
/// Members the record has keep their place.
pub(crate) fn observed_pull(current: &Entry<Pull>, remote: &RemotePull) -> Object {
    let (recorded, record) = (&current.value, current.object());
    let is_same_diff = recorded.remote.head_sha == remote.head_sha && recorded.remote.base_sha == remote.base_sha;
    let of_same_diff = |key: &str| match record.member(key) {
        kept if is_same_diff && !kept.is_undefined() => kept.clone(),
        _ => Value::Null,
    };
    let is_tested = recorded.tested_head_sha.as_deref() == Some(&*remote.head_sha);
    let mut next = record
        .clone()
        .with("remote", remote_value(remote))
        .with("tierJudgment", of_same_diff("tierJudgment"))
        .with("tierBasis", of_same_diff("tierBasis"))
        .with("developmentPassed", is_tested && recorded.development_passed);

    if has_passed_again(recorded, remote) {
        next.set("ciRepair", Value::Null);
    }

    let was_closed = recorded.remote.state == RemotePullState::Closed;
    if was_closed && remote.state == RemotePullState::Closed {
        return next;
    }
    let restarted = (was_closed && !remote.merge_queued).then_some(PullMergeState::NotRequested);
    if let Some(state) = ended_merge(remote.state).or(restarted) {
        set_merge_state(&mut next, state);
    } else if remote.merge_queued {
        next.set("mergeState", PullMergeState::Queued.as_str());
    } else if !is_same_diff || recorded.merge_state == PullMergeState::Queued {
        next.set("mergeState", PullMergeState::Blocked.as_str());
    }
    next
}

/// Records the merge state without a reason.
pub(crate) fn set_merge_state(pull: &mut Object, state: PullMergeState) {
    pull.set("mergeState", state.as_str()).set("mergeReasons", arr![]);
}

/// Adds to the pull request record `next`, as a read is about to record it, each required CI that is flaky on its head,
/// and answers how many it added: a check whose failure Milo re-ran on that head (the head's `ciRerun`) that the read
/// shows passed in another execution than the one the re-run replaced, whoever re-ran it. A check already recorded for
/// the head is not recorded again, and the latest [`FLAKY_KEPT`] records are kept.
pub fn observe_flaky(next: &mut Object, at: i64) -> usize {
    let remote = next.member("remote");
    let Some(head) = remote.member("headSha").as_js().filter(|head| !head.is_empty()) else { return 0 };
    let rerun = next.member("ciRerun");
    let is_head = |item: &Value| item.member("headSha").as_js() == Some(head);
    if !is_head(rerun) {
        return 0;
    }
    let checks = remote.member("checks").as_array().unwrap_or_default();
    let mut records = next.array("ciFlaky").unwrap_or_default().to_vec();
    let recorded = records.len();
    for name in string_list(rerun.member("names")) {
        let of_head =
            |item: &&Value| item.member("name").as_js().is_some_and(|found| *found == name) && is_head(item);
        let Some(check) = checks.iter().find(of_head) else { continue };
        let has_passed =
            check.member("status").as_js().is_some_and(|status| *status == *CiCheckStatus::Passed.as_str());
        // The read may still show the very execution the re-run replaced; only another one is the re-run's result.
        let replaced = rerun.member("replaced").member(&name).as_js();
        let is_replaced = replaced.is_some() && check.member("execution").as_js() == replaced;
        if !has_passed || is_replaced || records.iter().any(|record| of_head(&record)) {
            continue;
        }
        records.push(Value::from(obj! {
            "name" => name,
            "headSha" => head,
            "first" => CiCheckStatus::Failed.as_str(),
            "rerun" => CiCheckStatus::Passed.as_str(),
            "at" => at,
        }));
    }
    let added = records.len() - recorded;
    if added > 0 {
        records.drain(..records.len().saturating_sub(FLAKY_KEPT));
        next.set("ciFlaky", records);
    }
    added
}

/// The names of the required CI recorded flaky on the head of the pull request.
pub fn flaky_on(pull: &Pull, head: &str) -> Vec<String> {
    let records = pull.ci_flaky.iter().flatten().filter(|record| record.head_sha == head);
    unique(records.map(|record| record.name.clone()))
}

/// Whether the record leaves the failing required CI of its head to people because every failing check is flaky there.
pub fn is_left_flaky(pull: &Pull) -> bool {
    let left = pull.ci_repair.get();
    left.is_some_and(|left| left.head_sha == pull.remote.head_sha && left.reason == FLAKY_LEFT)
}

/// Whether the check fails on the head: a run of it failed there, and none that the repository enforces and trusts passed.
/// Another app may report a check of the same name.
pub fn fails_on_head(remote: &RemotePull, name: &str) -> bool {
    let is_enforced_pass = |run: &CiCheck| run.status == CiCheckStatus::Passed && run.trusted && run.enforced;
    runs_on_head(remote, name).any(|run| run.status == CiCheckStatus::Failed)
        && !runs_on_head(remote, name).any(is_enforced_pass)
}

fn runs_on_head<'a>(remote: &'a RemotePull, name: &str) -> impl Iterator<Item = &'a CiCheck> {
    remote.checks.iter().filter(move |check| check.name == name && check.head_sha == remote.head_sha)
}

/// Whether the flaky CI of the shown head that the record leaves to people passes there again.
fn has_passed_again(pull: &Pull, remote: &RemotePull) -> bool {
    let is_passing = |name: &String| {
        runs_on_head(remote, name).any(|run| run.status == CiCheckStatus::Passed) && !fails_on_head(remote, name)
    };
    is_left_flaky(pull)
        && pull.remote.head_sha == remote.head_sha
        && flaky_on(pull, &remote.head_sha).iter().all(is_passing)
}

/// The pull request as a review runtime receives it: without the protection's approval count and the checks' execution
/// identities, provider facts only merging and CI repair use.
pub fn reviewed_pull(remote: &RemotePull) -> RemotePull {
    let checks = remote.checks.iter().map(|check| CiCheck { execution: Nullable::Absent, ..check.clone() });
    RemotePull { required_approvals: Nullable::Absent, checks: checks.collect(), ..remote.clone() }
}
