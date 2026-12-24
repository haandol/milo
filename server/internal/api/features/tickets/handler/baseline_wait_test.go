package ticketshandler

import (
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func waitingRequest(state cstore.WorkRequestState) *cstore.WorkRequest {
	return &cstore.WorkRequest{ID: "r", ProjectID: "p", Revision: 1, CreatedAt: 1, UpdatedAt: 1, Title: "title", Body: "body",
		InitiatorID: "a", LogicalKey: "k", Source: cstore.WorkRequestSource{Provider: "jira", ObjectID: "1", Revision: "1"},
		State: state, DecisionIDS: []string{}}
}

// While the project's baseline awaits an administrator's adoption, a request whose next step needs it shows the
// wait reason after its stage; a finished request and a baseline that holds show nothing more.
func TestTicketViewShowsAWaitForTheBaselineAdoption(t *testing.T) {
	for _, item := range []struct {
		name     string
		request  *cstore.WorkRequest
		state    TicketReviewState
		awaits   bool
		expected []string
	}{
		{"ready for code work", waitingRequest(cstore.Ready), TicketReviewState{}, true,
			[]string{"- 단계: 코드 수정 대기", AwaitingBaselineNotice}},
		{"waiting for its ticket review", waitingRequest(cstore.Received), TicketReviewState{Needed: true}, true,
			[]string{"- 단계: 티켓 리뷰 대기", AwaitingBaselineNotice}},
		{"waiting for its decisions", waitingRequest(cstore.NeedsDecision), TicketReviewState{}, true,
			[]string{"- 단계: ADR 결정 확인을 기다립니다.", AwaitingBaselineNotice}},
		{"cancelled", waitingRequest(cstore.WorkRequestStateCancelled), TicketReviewState{}, true,
			[]string{"- 단계: 요청이 취소되었습니다."}},
		{"needing no change", waitingRequest(cstore.WorkRequestStateNoChange), TicketReviewState{}, true,
			[]string{"- 단계: 코드 변경이 필요 없다고 판단했습니다."}},
		{"on a baseline that holds", waitingRequest(cstore.Ready), TicketReviewState{}, false,
			[]string{"- 단계: 코드 수정 대기"}},
	} {
		t.Run(item.name, func(t *testing.T) {
			view := ViewTicket([]*cstore.WorkRequest{item.request}, nil, nil, nil, item.state, item.awaits)
			if view == nil || !slices.Equal(view.Lines, item.expected) {
				t.Fatalf("view %+v, want lines %q", view, item.expected)
			}
		})
	}
}

// The baseline awaits an administrator once it no longer holds and the preparation of the current version that
// started since it stopped holding finished without renewing it.
func TestBaselineAwaitsAdoptionAfterItsPreparationFinished(t *testing.T) {
	stale := &cstore.Baseline{ID: "b", Status: cstore.BaselineStatusStale, UpdatedAt: 100}
	refresh := func(status cstore.RunStatus, createdAt float64, requestID *string) *cstore.RunsClass {
		return &cstore.RunsClass{ID: "run", Kind: cstore.RunKindBaseline, Status: status, CreatedAt: createdAt, RequestID: requestID}
	}
	for _, item := range []struct {
		name     string
		baseline *cstore.Baseline
		runs     []*cstore.RunsClass
		awaits   bool
	}{
		{"no baseline", nil, []*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 200, nil)}, false},
		{"an adopted baseline", &cstore.Baseline{ID: "b", Status: cstore.BaselineStatusAdopted, UpdatedAt: 100},
			[]*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 200, nil)}, false},
		{"no preparation yet", stale, nil, false},
		{"a preparation under way", stale, []*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 200, nil),
			refresh(cstore.RunStatusRunning, 300, nil)}, false},
		{"a queued preparation", stale, []*cstore.RunsClass{refresh(cstore.RunStatusQueued, 200, nil)}, false},
		{"a preparation from before it stopped holding", stale, []*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 50, nil)}, false},
		{"a request's own baseline run", stale, []*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 200, pointer("r"))}, false},
		{"a finished preparation", stale, []*cstore.RunsClass{refresh(cstore.RunStatusCompleted, 200, nil)}, true},
		{"a failed preparation", stale, []*cstore.RunsClass{refresh(cstore.RunStatusFailed, 200, nil)}, true},
	} {
		t.Run(item.name, func(t *testing.T) {
			if got := BaselineAwaitsAdoption(item.baseline, item.runs); got != item.awaits {
				t.Fatalf("awaits %v, want %v", got, item.awaits)
			}
		})
	}
}
