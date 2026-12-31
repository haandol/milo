use cstore::{TicketReview, TicketReviewBasis, TicketReviewRequiredItem, TicketTicketReviewStatus};
use workscope::scope::MODEL_NOT_ADOPTED;
use workscope::ticket::*;

use super::texts;

const REFUND: &str = "Which delivery window allows a refund?";

fn unverified(path: &str) -> String {
    format!("{AFFECTED_PATH_UNVERIFIED}{path}")
}

#[test]
fn a_requester_is_asked_only_what_a_requester_can_answer() {
    let points = [
        MODEL_NOT_ADOPTED,
        REFUND,
        &unverified("src/a.ts"),
        EVIDENCE_UNVERIFIED,
        &unverified("src/b.ts"),
        REFUND,
        IMPORTANCE_UNKNOWN,
    ];
    let (questions, causes) = split_causes(&texts(&points));
    assert_eq!(questions, [REFUND]);
    let path_cause = "영향받는 대상을 고정 소스에서 확인해야 합니다.";
    assert_eq!(causes, [MODEL_NOT_ADOPTED, path_cause, EVIDENCE_UNVERIFIED, IMPORTANCE_UNKNOWN]);
    assert_eq!(split_causes(&[]), (vec![], vec![]));
}

#[test]
fn a_failed_review_is_milos_own_only_when_it_asks_nothing_else() {
    fn review(status: TicketTicketReviewStatus, questions: &[&str]) -> TicketReview {
        TicketReview { questions: texts(questions), ..TicketReview::new(TicketReviewBasis::Analysis, status) }
    }
    let failed = |questions: &[&str]| review(TicketTicketReviewStatus::Failed, questions);
    let missing_intent =
        TicketReview { missing: vec![TicketReviewRequiredItem::Intent], ..failed(&[MODEL_NOT_ADOPTED]) };
    for (name, review, expected) in [
        ("model not adopted", failed(&[MODEL_NOT_ADOPTED]), true),
        ("unconfirmed inputs", failed(&[FIXED_INPUTS_CHANGED, &unverified("src/a.ts")]), true),
        ("requester's question", failed(&[REFUND]), false),
        ("mixed questions", failed(&[MODEL_NOT_ADOPTED, REFUND]), false),
        ("missing intent", missing_intent, false),
        ("no questions", failed(&[]), false),
        ("passed", review(TicketTicketReviewStatus::Passed, &[MODEL_NOT_ADOPTED]), false),
    ] {
        assert_eq!(milo_caused_failure(Some(&review)), expected, "{name}");
    }
    assert!(!milo_caused_failure(None));
}
