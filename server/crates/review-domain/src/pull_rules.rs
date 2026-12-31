//! What Milo's records and a provider's answers say about the tier writes on a pull request.

use std::collections::HashSet;

use cstore::{Capabilities, Pull, PullTierLabel, RemotePull, RemotePullState};
use domain::PullReviewState;

/// Whether a sequenced tier write key follows a confirmed write of the same decision: the effect was withdrawn or found
/// gone since, or only Milo's record of it was lost, so a read decides whether it is written again.
pub fn is_written_again(key: &str) -> bool {
    !key.ends_with(":1")
}

/// The heads Milo published on a pull request's branch.
pub fn milo_heads(pull: &Pull) -> &[String] {
    match (&pull.published_heads, &pull.published_head_sha) {
        (Some(heads), _) => heads,
        (None, Some(head)) if !head.is_empty() => std::slice::from_ref(head),
        _ => &[],
    }
}

/// A pull request's changed lines: added plus deleted, over its files.
pub(crate) fn changed_lines(remote: &RemotePull) -> f64 {
    remote.files.iter().fold(0.0, |lines, file| lines + file.additions + file.deletions)
}

/// Whether two lists hold the same distinct items.
pub fn is_same_set(left: &[String], right: &[String]) -> bool {
    left.iter().collect::<HashSet<_>>() == right.iter().collect::<HashSet<_>>()
}

/// Whether a provider read shows Milo's request of `identities` for `required` approvals in place: every one is requested
/// or has reviewed, and on CodeCommit Milo's approval rule needs exactly that count from exactly them.
pub fn is_request_shown(state: &PullReviewState, code_commit: bool, required: f64, identities: &[String]) -> bool {
    let is_reached = |identity: &String| {
        state.requested.contains(identity) || state.reviews.iter().any(|review| review.identity == *identity)
    };
    let is_ruled = || {
        state.rule.as_ref().is_some_and(|rule| rule.required == required && is_same_set(&rule.members, identities))
    };
    identities.iter().all(is_reached) && (!code_commit || is_ruled())
}

/// The judgment a rule write of Milo's was made for.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleBasis {
    pub tier: PullTierLabel,
    pub fingerprint: String,
    /// When the judgment was made; None for a hold of a head not judged yet.
    pub at: Option<f64>,
}

/// Whether Milo's record of its CodeCommit rule for a head, written for `basis`, clears the voided mark of the stored
/// pull request: a rule of the high tier's count holds the head whatever judgment it was written for, and a rule of the
/// judgment the pull request still holds is the head's judged rule, so either clears the mark. A judgment a rubric change
/// voided while its rule was on the way is no longer held, and then the mark stays, so the next control pass holds the
/// head until it is judged again. Without a mark there is nothing to clear.
pub fn clears_voided_rule(current: &Pull, basis: &RuleBasis) -> bool {
    let is_voided = current.voided_rule_head_sha.get().is_some_and(|head| !head.is_empty());
    let is_judged = current
        .tier_judgment
        .get()
        .is_some_and(|judgment| basis.at == Some(judgment.at) && judgment.fingerprint == basis.fingerprint);
    is_voided && (basis.tier == PullTierLabel::High || is_judged)
}

/// Why apply mode cannot request reviews or merge on a connection now: the CI read, reviewer request and approval read,
/// and conditional merge capabilities it needs that are not confirmed. None while all three are. The mode stays as it is;
/// Milo resumes once all three are confirmed again.
pub fn apply_unconfirmed(capabilities: &Capabilities) -> Option<String> {
    let needed = [
        ("CI 조회", capabilities.checks),
        ("리뷰어 요청과 승인 확인", capabilities.review.get().copied()),
        ("조건부 병합", capabilities.merge),
    ];
    let missing: Vec<&str> =
        needed.iter().filter(|(_, confirmed)| *confirmed != Some(true)).map(|(name, _)| *name).collect();
    (!missing.is_empty()).then(|| {
        let missing = missing.join("·");
        format!("연결의 {missing} 능력이 확인되지 않아, 다시 확인될 때까지 Milo가 리뷰 요청과 병합을 멈춥니다.")
    })
}

/// Whether Milo still records a tier label, a showing tier comment, a review request for the current head, or reviewer
/// requests and an approval rule an earlier head left on the provider on a pull request that is not merged: what a
/// processing mode may have to withdraw from it.
pub fn holds_tier_writes(pull: &Pull) -> bool {
    pull.remote.state != RemotePullState::Merged
        && (pull.review_request.get().is_some()
            || pull.provider_review.get().is_some()
            || pull.tier_label.get().is_some()
            || pull.tier_comment.get().is_some_and(|comment| comment.shows == Some(true)))
}
