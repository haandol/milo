//! Whether external CI passed what Milo delivered at once.

use cstore::{CiCheckStatus, Pull};

/// Whether a merged request's required external CI passed on the first head Milo published, as its records show. A head
/// whose CI Milo ran again or repaired means it did not; a single Milo head that was merged and shows every required CI
/// passed means it did. Anything else, such as no required CI, a person's commit or a new head for another reason, cannot
/// be established: None.
pub fn ci_passed_first(pull: &Pull, required_ci: &[String]) -> Option<bool> {
    if required_ci.is_empty() {
        return None;
    }
    let has_heads = |heads: &Option<Vec<String>>| heads.as_ref().is_some_and(|heads| !heads.is_empty());
    if has_heads(&pull.ci_reruns) || has_heads(&pull.ci_repairs) {
        return Some(false);
    }
    let merged = &pull.remote.head_sha;
    let is_first = match &pull.published_heads {
        Some(heads) => heads.len() == 1 && heads.contains(merged),
        None => pull.published_head_sha.as_ref() == Some(merged),
    };
    let has_passed = |name: &String| {
        pull.remote.checks.iter().any(|check| {
            check.name == *name
                && check.status == CiCheckStatus::Passed
                && check.trusted
                && check.head_sha == *merged
        })
    };
    (is_first && required_ci.iter().all(has_passed)).then_some(true)
}
