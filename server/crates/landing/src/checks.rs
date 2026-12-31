//! What the provider shows of a pull request's required CI and target.

use cstore::{CiCheck, CiCheckStatus, Profile, Pull, RemotePull};
use domain::external_checks_passed;

/// The required CI of the profile that failed on the current head, in the profile's order; none once the required CI
/// passed as a whole.
pub(crate) fn failing_required(profile: &Profile, remote: &RemotePull) -> Vec<String> {
    let is_failed = |check: &CiCheck| check.head_sha == remote.head_sha && check.status == CiCheckStatus::Failed;
    let failed = |name: &&String| remote.checks.iter().any(|check| check.name == **name && is_failed(check));
    if external_checks_passed(&profile.required_ci, remote) {
        return Vec::new();
    }
    profile.required_ci.iter().filter(failed).cloned().collect()
}

/// The head's check with the name.
fn head_check<'a>(remote: &'a RemotePull, name: &str) -> Option<&'a CiCheck> {
    remote.checks.iter().find(|check| check.name == name && check.head_sha == remote.head_sha)
}

/// The provider's execution identity of the head's check with the name.
pub(crate) fn execution_of<'a>(remote: &'a RemotePull, name: &str) -> Option<&'a str> {
    head_check(remote, name)?.execution.get().map(String::as_str)
}

/// Whether the head's check shows a re-run: it runs again, or reports a different execution than the one the re-run
/// replaced.
pub(crate) fn has_restarted(remote: &RemotePull, name: &str, replaced: Option<&str>) -> bool {
    let Some(check) = head_check(remote, name) else { return false };
    let execution = check.execution.get().map(String::as_str).filter(|execution| !execution.is_empty());
    check.status == CiCheckStatus::Pending || (replaced.is_some() && execution.is_some() && execution != replaced)
}

/// Whether the provider shows that the head does not contain the target tip.
pub(crate) fn is_behind(remote: &RemotePull) -> bool {
    remote.up_to_date.get() == Some(&false)
}

/// Whether the head is the one Milo last published.
pub(crate) fn is_published(pull: &Pull) -> bool {
    pull.published_head_sha.as_ref() == Some(&pull.remote.head_sha)
}

/// Whether the profile allows the single CI re-run. A provider without re-runs answers that it re-ran nothing.
pub(crate) fn allows_rerun(profile: &Profile) -> bool {
    let landing = profile.factory.as_ref().and_then(|factory| factory.landing.as_ref());
    landing.and_then(|landing| landing.ci_retries).unwrap_or(1.0) >= 1.0
}

/// Whether the head had its single CI re-run.
pub(crate) fn had_rerun(pull: &Pull) -> bool {
    pull.ci_reruns.iter().flatten().any(|head| *head == pull.remote.head_sha)
}

/// Whether the failing required check is ready for its repair round where the profile allows a re-run: the head had its
/// single re-run, and that did not cover the check, did not re-run it, or it failed again in another execution than the
/// one the re-run replaced. A head that returned after a later head's re-run replaced its record already had its single
/// re-run. An unclear re-run that a later pass (`is_new` false) still shows unrestarted re-ran nothing.
pub(crate) fn failed_after_rerun(pull: &Pull, name: &str, is_new: bool) -> bool {
    if !had_rerun(pull) {
        return false;
    }
    let Some(record) = pull.ci_rerun.get().filter(|record| record.head_sha == pull.remote.head_sha) else {
        return true;
    };
    let is_named = |names: &[String]| names.iter().any(|named| named == name);
    let was_rerun = record.rerun.as_deref().map(is_named);
    if !is_named(&record.names) || was_rerun == Some(false) {
        return true;
    }
    // The provider may still show the replaced failure right after the re-run: that is not the re-run's result.
    let replaced = record.replaced.get(name).and_then(Option::as_deref);
    execution_of(&pull.remote, name) != replaced || (was_rerun.is_none() && !is_new)
}
