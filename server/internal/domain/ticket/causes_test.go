package ticket

import (
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/workscope"
)

// A ticket review asks the requester only what the requester can answer: Milo's own causes (a model not adopted
// for the baseline, control-side verification gaps, an affected path not found in the fixed source) are split off,
// each once, and everything else stays a question in its order.
func TestSplitCausesKeepsOnlyRequesterQuestions(t *testing.T) {
	refund := "Which delivery window allows a refund?"
	questions, causes := SplitCauses([]string{workscope.ModelNotAdopted, refund, AffectedPathUnverified + "src/a.ts",
		EvidenceUnverified, AffectedPathUnverified + "src/b.ts", refund, ImportanceUnknown})
	if !slices.Equal(questions, []string{refund}) {
		t.Fatalf("questions %q", questions)
	}
	want := []string{workscope.ModelNotAdopted, "영향받는 대상을 고정 소스에서 확인해야 합니다.", EvidenceUnverified, ImportanceUnknown}
	if !slices.Equal(causes, want) {
		t.Fatalf("causes %q, want %q", causes, want)
	}
	if questions, causes := SplitCauses(nil); questions == nil || causes == nil || len(questions)+len(causes) != 0 {
		t.Fatalf("empty split %q %q", questions, causes)
	}
}

// A failed review is Milo's only when it names no missing item and every question is one of Milo's causes; a
// review the requester has to answer (a missing intent or goal, or one real question) stays theirs.
func TestMiloCausedFailureOnlyForMiloOnlyQuestions(t *testing.T) {
	failed := func(missing []cstore.TicketReviewRequiredItem, questions ...string) *cstore.TicketReview {
		return &cstore.TicketReview{Status: cstore.TicketTicketReviewStatusFailed, Missing: missing, Questions: questions}
	}
	for _, c := range []struct {
		name   string
		review *cstore.TicketReview
		want   bool
	}{
		{"model not adopted", failed(nil, workscope.ModelNotAdopted), true},
		{"control-side causes", failed(nil, FixedInputsChanged, AffectedPathUnverified+"src/a.ts"), true},
		{"requester question", failed(nil, "Which delivery window allows a refund?"), false},
		{"mixed questions", failed(nil, workscope.ModelNotAdopted, "Which delivery window allows a refund?"), false},
		{"missing intent", failed([]cstore.TicketReviewRequiredItem{cstore.Intent}, workscope.ModelNotAdopted), false},
		{"no questions", failed(nil), false},
		{"passed", &cstore.TicketReview{Status: cstore.TicketTicketReviewStatusPassed, Questions: []string{workscope.ModelNotAdopted}}, false},
		{"no review", nil, false},
	} {
		if got := MiloCausedFailure(c.review); got != c.want {
			t.Errorf("%s: %v, want %v", c.name, got, c.want)
		}
	}
}
