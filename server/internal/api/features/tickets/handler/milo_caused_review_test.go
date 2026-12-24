package ticketshandler

import (
	"context"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/domain/workscope"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// clarifying is a world whose plain request waits for clarification after a failed review asking the questions
// given, with the items missing given.
func clarifying(t *testing.T, missing []cstore.TicketReviewRequiredItem, questions ...string) *world {
	t.Helper()
	w := newWorld(t, editRequest(t, "plain", func(record *jsjson.Object) {
		record.Set("state", string(cstore.NeedsClarification))
	}))
	input := shown(t, at(w.fixture, "reviewInput"))
	input.Status, input.Missing, input.Questions = cstore.TicketTicketReviewStatusFailed, missing, questions
	if missing == nil {
		input.Missing = []cstore.TicketReviewRequiredItem{}
	}
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := RecordTicketReview(ctx, w.ctx, w.request(t, "plain"), "run-1", input)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return w
}

func (w *world) reopen(t *testing.T) bool {
	t.Helper()
	var reopened bool
	if err := w.atomic(t, func(ctx context.Context) error {
		var err error
		reopened, err = ReopenMiloCausedReview(ctx, w.ctx, w.request(t, "plain"))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return reopened
}

func (w *world) audited(t *testing.T, action string) int {
	t.Helper()
	entries, err := w.store.History(t.Context(), w.id("project"), 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	count := 0
	for _, entry := range entries {
		if entry.Action == action && entry.ActorID == "system" {
			count++
		}
	}
	return count
}

// A failed review that asked the requester only what Milo itself has to resolve (no model adopted, a control-side
// verification gap) is withdrawn without an edit: the request is received again with no analysis, so the same
// content is reviewed once more, and the new verdict replaces the withdrawn one under the same id. Milo's
// withdrawal writes no new request revision of the ticket's content and is audited once.
func TestAMiloCausedFailedReviewIsReviewedAgainWithoutAnEdit(t *testing.T) {
	w := clarifying(t, nil, workscope.ModelNotAdopted, ticket.AffectedPathUnverified+"src/a.ts")
	before := w.request(t, "plain")
	review, err := TicketReviewOf(t.Context(), w.ctx, before)
	if err != nil || review == nil {
		t.Fatalf("recorded review %v %v", review, err)
	}
	if caused, err := MiloCausedReview(t.Context(), w.ctx, before); err != nil || !caused {
		t.Fatalf("milo caused %v %v", caused, err)
	}
	if !w.reopen(t) {
		t.Fatal("the review was not reopened")
	}
	after := w.request(t, "plain")
	if after.State != cstore.Received || after.Analysis != nil || after.Source.Revision != before.Source.Revision ||
		after.Title != before.Title || after.Body != before.Body {
		t.Fatalf("request after %+v", after)
	}
	if withdrawn, err := TicketReviewOf(t.Context(), w.ctx, after); err != nil || withdrawn != nil {
		t.Fatalf("withdrawn review %v %v", withdrawn, err)
	}
	if got := w.audited(t, "ticket_review.withdrawn"); got != 1 {
		t.Fatalf("audited %d withdrawals", got)
	}
	if w.reopen(t) {
		t.Fatal("a received request was reopened again")
	}
	input := shown(t, at(w.fixture, "reviewInput"))
	if err := w.atomic(t, func(ctx context.Context) error {
		_, err := RecordTicketReview(ctx, w.ctx, after, "run-2", input)
		return err
	}); err != nil {
		t.Fatalf("reviewing again: %v", err)
	}
	again, _ := TicketReviewOf(t.Context(), w.ctx, w.request(t, "plain"))
	if again == nil || again.ID != review.ID || again.Status != cstore.TicketTicketReviewStatusPassed {
		t.Fatalf("review again %+v", again)
	}
}

// A failed review the requester has to answer — a real question, a missing intent or goal, or a real question
// among Milo's causes — stays as it is until the ticket is edited.
func TestARequesterCausedFailedReviewIsNotReviewedAgain(t *testing.T) {
	refund := "Which delivery window allows a refund?"
	for _, c := range []struct {
		name      string
		missing   []cstore.TicketReviewRequiredItem
		questions []string
	}{
		{"a requester question", nil, []string{refund}},
		{"a missing intent", []cstore.TicketReviewRequiredItem{cstore.Intent}, []string{workscope.ModelNotAdopted}},
		{"a question among Milo's causes", nil, []string{workscope.ModelNotAdopted, refund}},
	} {
		t.Run(c.name, func(t *testing.T) {
			w := clarifying(t, c.missing, c.questions...)
			if caused, err := MiloCausedReview(t.Context(), w.ctx, w.request(t, "plain")); err != nil || caused {
				t.Fatalf("milo caused %v %v", caused, err)
			}
			if w.reopen(t) {
				t.Fatal("reopened")
			}
			request := w.request(t, "plain")
			review, err := TicketReviewOf(t.Context(), w.ctx, request)
			if err != nil || review == nil || request.State != cstore.NeedsClarification || w.audited(t, "ticket_review.withdrawn") != 0 {
				t.Fatalf("request %s review %v %v", request.State, review, err)
			}
		})
	}
}

// While the ontology is on and no business model is adopted for the baseline, a ticket waiting for its review
// says why and how it proceeds; a ticket whose review does not wait for the model says nothing of it.
func TestTicketViewShowsAWaitForTheBusinessModel(t *testing.T) {
	for _, item := range []struct {
		name     string
		request  *cstore.WorkRequest
		state    TicketReviewState
		expected []string
	}{
		{"waiting for its review", waitingRequest(cstore.Received), TicketReviewState{Needed: true, AwaitsModel: true},
			[]string{"- 단계: 티켓 리뷰 대기", AwaitingModelNotice}},
		{"with a model ready", waitingRequest(cstore.Received), TicketReviewState{Needed: true},
			[]string{"- 단계: 티켓 리뷰 대기"}},
		{"ready for code work", waitingRequest(cstore.Ready), TicketReviewState{AwaitsModel: true},
			[]string{"- 단계: 코드 수정 대기"}},
	} {
		t.Run(item.name, func(t *testing.T) {
			view := ViewTicket([]*cstore.WorkRequest{item.request}, nil, nil, nil, item.state, false)
			if view == nil || !slices.Equal(view.Lines, item.expected) {
				t.Fatalf("view %+v, want lines %q", view, item.expected)
			}
		})
	}
}
