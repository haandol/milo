package runshandler

import (
	"errors"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// reviewedClarification is the recorded acceptance of a ticket request's analysis that asks the requester a
// question, with the analysis's uncertainties replaced by those given.
func reviewedClarification(t *testing.T, uncertainties ...string) *jsjson.Object {
	t.Helper()
	const name = "analysis-premises.test.ts > a replaced request revision starts no further work > starts no analysis " +
		"or code work for the earlier ready revision while the newer ticket revision is needs_clarification"
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		if text(item, "test") != name || text(item, "call") != "accept" || at(item, "failure") != nil {
			continue
		}
		parsed, err := jsjson.Parse(asJSON(item))
		if err != nil {
			t.Fatal(err)
		}
		copied := parsed.(*jsjson.Object)
		listed := make([]any, len(uncertainties))
		for i, uncertainty := range uncertainties {
			listed[i] = uncertainty
		}
		for _, analysis := range []any{at(copied, "args", "candidate", "analysis"), at(copied, "args", "result", "candidate", "analysis")} {
			analysis.(*jsjson.Object).Set("uncertainties", listed)
		}
		return copied
	}
	t.Fatal("no recorded acceptance of a ticket request's clarification")
	return nil
}

// newTicketReviews are the ticket reviews the store holds that the recorded call did not start from.
func newTicketReviews(t *testing.T, r *candidateReplay, item *jsjson.Object) []*cstore.TicketReview {
	t.Helper()
	before := byKindAndID(recordedState(at(item, "before")))["ticketReviews"]
	var reviews []*cstore.TicketReview
	for id, body := range r.records(t)["ticketReviews"] {
		if _, ok := before[id]; ok {
			continue
		}
		var review cstore.TicketReview
		if err := cstore.Decode("ticketReviews", []byte(body), &review); err != nil {
			t.Fatal(err)
		}
		reviews = append(reviews, &review)
	}
	return reviews
}

// An analysis of a ticket request whose only open points are Milo's own — here evidence the control service
// could not verify in the fixed source — records no verdict: it is refused naming those causes, so the run fails
// and is tried again, and nothing is written or audited.
func TestATicketReviewWithOnlyMiloCausesRecordsNoVerdict(t *testing.T) {
	item := reviewedClarification(t, ticket.EvidenceUnverified)
	r := newCandidateReplay(t, item, nil)
	err := r.call(t, item)
	var rejected *domain.ModelOutputRejected
	if !errors.As(err, &rejected) || !slices.Equal(rejected.Unverified, []string{ticket.EvidenceUnverified}) {
		t.Fatalf("accepted with %v, want the refusal naming the unverified evidence", err)
	}
	assertRecords(t, r, byKindAndID(recordedState(at(item, "before"))))
}

// Where a requester question remains, the review fails with only that question: Milo's own causes the analysis
// also recorded are not asked of the requester.
func TestATicketReviewAsksTheRequesterOnlyWhatTheyCanAnswer(t *testing.T) {
	refund := "Which delivery window allows a refund?"
	item := reviewedClarification(t, ticket.EvidenceUnverified, refund, ticket.ContractUnevidenced)
	r := newCandidateReplay(t, item, nil)
	if err := r.call(t, item); err != nil {
		t.Fatal(err)
	}
	reviews := newTicketReviews(t, r, item)
	if len(reviews) != 1 || reviews[0].Status != cstore.TicketTicketReviewStatusFailed ||
		!slices.Equal(reviews[0].Questions, []string{refund}) || ticket.MiloCausedFailure(reviews[0]) {
		t.Fatalf("reviews %+v", reviews)
	}
}
