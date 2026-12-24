package ticket

import (
	"slices"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/workscope"
)

// The open points an analysis records of what the control service could not confirm of its own work: the
// inputs it fixed changed while it ran, or the evidence it cites does not hold in the fixed source. A requester
// cannot answer them by editing the ticket.
const (
	FixedInputsChanged     = "분석에 고정한 요청·기준선·소스·업무 모델의 현재 개정을 확인해야 합니다."
	EvidenceUnverified     = "분류 근거의 현재 위치·내용·개정을 확인해야 합니다."
	ImportanceUnknown      = "영향 중요도의 근거를 확인해야 합니다."
	ContractUnevidenced    = "채택된 구현 계약의 근거를 확인해야 합니다."
	AffectedPathUnverified = "영향받는 대상을 고정 소스에서 확인해야 합니다: "
)

// miloCauses are the open points of an analysis that are Milo's own to resolve, never the requester's: a premise
// the project's setup has not made ready (the ontology is on without a model adopted for the baseline and source)
// and what the control service could not confirm. An affected path is named after its fixed prefix.
var miloCauses = []string{workscope.ModelNotAdopted, workscope.BasisChanged, workscope.ImportanceUnevidenced, FixedInputsChanged,
	EvidenceUnverified, ImportanceUnknown, ContractUnevidenced}

// MiloCause is the open point as Milo states it, without what the analysis named, and whether it is one of
// Milo's own causes (see miloCauses): a ticket review records none of them as a question for the requester.
func MiloCause(question string) (string, bool) {
	if strings.HasPrefix(question, AffectedPathUnverified) {
		return strings.TrimSuffix(AffectedPathUnverified, ": ") + ".", true
	}
	return question, slices.Contains(miloCauses, question)
}

// SplitCauses separates an analysis's open points into the questions a requester answers by editing the ticket
// and Milo's own causes, each once, in their order.
func SplitCauses(uncertainties []string) (questions, causes []string) {
	questions, causes = []string{}, []string{}
	for _, item := range uncertainties {
		if cause, own := MiloCause(item); own {
			if !slices.Contains(causes, cause) {
				causes = append(causes, cause)
			}
		} else if !slices.Contains(questions, item) {
			questions = append(questions, item)
		}
	}
	return questions, causes
}

// MiloCausedFailure reports whether a failed review is no verdict of the requester's: it names no missing item
// and every question it asks is one of Milo's own causes. Such a review is withdrawn and the content reviewed
// again once its premise is ready, without an edit.
func MiloCausedFailure(review *cstore.TicketReview) bool {
	if review == nil || review.Status != cstore.TicketTicketReviewStatusFailed || len(review.Missing) > 0 || len(review.Questions) == 0 {
		return false
	}
	return !slices.ContainsFunc(review.Questions, func(question string) bool {
		_, own := MiloCause(question)
		return !own
	})
}
