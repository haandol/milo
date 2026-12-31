use cstore::{TicketReview, TicketTicketReviewStatus};

use crate::scope::{BASIS_CHANGED, IMPORTANCE_UNEVIDENCED, MODEL_NOT_ADOPTED};

// The open points an analysis records of what the control service could not confirm of its own work: the inputs it
// fixed changed while it ran, or the evidence it cites does not hold in the fixed source.

pub const FIXED_INPUTS_CHANGED: &str = "분석에 고정한 요청·기준선·소스·업무 모델의 현재 개정을 확인해야 합니다.";
pub const EVIDENCE_UNVERIFIED: &str = "분류 근거의 현재 위치·내용·개정을 확인해야 합니다.";
pub const IMPORTANCE_UNKNOWN: &str = "영향 중요도의 근거를 확인해야 합니다.";
pub const CONTRACT_UNEVIDENCED: &str = "채택된 구현 계약의 근거를 확인해야 합니다.";
/// Starts the open point that names an affected path.
pub const AFFECTED_PATH_UNVERIFIED: &str = "영향받는 대상을 고정 소스에서 확인해야 합니다: ";

const AFFECTED_PATH_CAUSE: &str = "영향받는 대상을 고정 소스에서 확인해야 합니다.";

const MILO_CAUSES: [&str; 7] = [
    MODEL_NOT_ADOPTED,
    BASIS_CHANGED,
    IMPORTANCE_UNEVIDENCED,
    FIXED_INPUTS_CHANGED,
    EVIDENCE_UNVERIFIED,
    IMPORTANCE_UNKNOWN,
    CONTRACT_UNEVIDENCED,
];

/// The open point as Milo states it, without the path the analysis named, when it is Milo's own to resolve: a premise
/// the project's setup has not made ready, or what the control service could not confirm. A requester cannot answer
/// such a point by editing the ticket, so a ticket review never asks it.
pub fn milo_cause(question: &str) -> Option<&'static str> {
    if question.starts_with(AFFECTED_PATH_UNVERIFIED) {
        return Some(AFFECTED_PATH_CAUSE);
    }
    MILO_CAUSES.into_iter().find(|cause| *cause == question)
}

/// Separates an analysis's open points into the questions a requester answers by editing the ticket and Milo's own
/// causes, each once, in their order.
pub fn split_causes(uncertainties: &[String]) -> (Vec<String>, Vec<String>) {
    let (mut questions, mut causes) = (Vec::new(), Vec::new());
    for point in uncertainties {
        let (texts, text) = match milo_cause(point) {
            Some(cause) => (&mut causes, cause),
            None => (&mut questions, point.as_str()),
        };
        if !texts.iter().any(|known| known == text) {
            texts.push(text.to_owned());
        }
    }
    (questions, causes)
}

/// Whether a failed review is no verdict of the requester's: it names no missing item and every question it asks is one
/// of Milo's own causes. Such a review is withdrawn, and the content is reviewed again once its premise is ready,
/// without an edit.
pub fn milo_caused_failure(review: Option<&TicketReview>) -> bool {
    review.is_some_and(|review| {
        review.status == TicketTicketReviewStatus::Failed
            && review.missing.is_empty()
            && !review.questions.is_empty()
            && review.questions.iter().all(|question| milo_cause(question).is_some())
    })
}
