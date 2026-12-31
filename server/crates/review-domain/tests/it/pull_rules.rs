//! What Milo's records and a provider's answers say about the tier writes on a pull request.

use std::sync::LazyLock;

use cstore::{Capabilities, Pull};
use domain::{ApprovalRule, PullReview, PullReviewState, ReviewStatus};
use jsjson::Value;
use review_domain::*;

use crate::support::{cases, read};

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../testdata/rules.json")).unwrap());

/// The recorded pull request. Its merge state is none the contract knows and its judgment holds the read members only, so
/// what the contract requires is filled in from a whole judgment; nothing here reads it.
fn pull(case: &Value) -> Pull {
    let mut recorded = case.member("pull").as_object().unwrap().clone().with("mergeState", "unknown");
    if let Some(judgment) = recorded.object("tierJudgment") {
        let mut whole = cases(&RECORDED, "comments")[0].member("judgment").as_object().unwrap().clone();
        whole.extend(judgment.iter());
        recorded.set("tierJudgment", whole);
    }
    read(&recorded.into())
}

fn expected(case: &Value, key: &str) -> bool {
    case.member(key).as_bool().unwrap()
}

#[test]
fn apply_mode_names_every_capability_that_is_not_confirmed() {
    for case in cases(&RECORDED, "capabilities") {
        let capabilities: Capabilities = read(case.member("capabilities"));
        assert_eq!(apply_unconfirmed(&capabilities), read::<Option<String>>(case.member("reason")));
    }
}

#[test]
fn a_review_request_is_shown_when_the_provider_holds_it_for_the_same_identities_and_count() {
    for case in cases(&RECORDED, "shown") {
        let state = case.member("state");
        let review = |review: &Value| PullReview {
            identity: read(review.member("identity")),
            state: ReviewStatus::Approved,
            sha: None,
            bot: false,
        };
        let rule = state.member("rule");
        let state = PullReviewState {
            requested: read(state.member("requested")),
            reviews: state.member("reviews").as_array().unwrap().iter().map(review).collect(),
            rule: rule.truthy().then(|| ApprovalRule {
                required: read(rule.member("required")),
                members: read(rule.member("members")),
                overridden: false,
            }),
            ..PullReviewState::default()
        };
        let identities: Vec<String> = read(case.member("identities"));
        let shown =
            is_request_shown(&state, expected(case, "codecommit"), read(case.member("required")), &identities);
        assert_eq!(shown, expected(case, "shown"), "{case:?}");
    }
}

#[test]
fn a_rule_clears_the_voided_mark_when_it_holds_the_head_or_is_the_judged_one() {
    for case in cases(&RECORDED, "unvoids") {
        let basis = case.member("basis");
        let basis = RuleBasis {
            tier: read(basis.member("tier")),
            fingerprint: read(basis.member("fingerprint")),
            at: read(basis.member("at")),
        };
        assert_eq!(clears_voided_rule(&pull(case), &basis), expected(case, "clears"), "{case:?}");
    }
}

#[test]
fn an_unmerged_pull_request_holds_the_tier_writes_milo_recorded() {
    for case in cases(&RECORDED, "holds") {
        assert_eq!(holds_tier_writes(&pull(case)), expected(case, "holds"), "{case:?}");
    }
}

#[test]
fn the_heads_milo_published_are_those_it_recorded() {
    for case in cases(&RECORDED, "heads") {
        assert_eq!(milo_heads(&pull(case)), read::<Vec<String>>(case.member("heads")), "{case:?}");
    }
}

#[test]
fn lists_are_the_same_set_whatever_their_order_and_repetitions() {
    for case in cases(&RECORDED, "sameSets") {
        let [left, right] = ["left", "right"].map(|side| read::<Vec<String>>(case.member(side)));
        assert_eq!(is_same_set(&left, &right), expected(case, "same"), "{left:?} and {right:?}");
    }
}

#[test]
fn only_the_first_write_of_a_decision_is_not_written_again() {
    for case in cases(&RECORDED, "again") {
        let key: String = read(case.member("key"));
        assert_eq!(is_written_again(&key), expected(case, "again"), "{key}");
    }
}
