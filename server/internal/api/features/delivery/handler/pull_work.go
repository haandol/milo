// Package deliveryhandler holds the delivery feature's services: why Milo leaves a request's open pull request
// to people, the description and title of a publication, the rules that settle and read back Milo's commits
// on a pull request, and the merge state a read records.
package deliveryhandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// HeadKeyPrefix is the start of the key of every receipt Milo admits for one head of a pull request — merges,
// integration commits, review requests: what follows names what else the write rested on, so the receipts of a
// head share it.
func HeadKeyPrefix(pullID, head string) string { return pullID + ":" + head + ":" }

// StoppedOrUnconfirmed reports whether a run was stopped or ended without a confirmed end, so nothing more may
// rest on its work.
func StoppedOrUnconfirmed(run *cstore.RunsClass) bool {
	return run.CancelRequested || run.Stage == "termination_unknown" || run.Status == cstore.RunStatusUnknown
}

// PullWorkStop is why Milo leaves a request's open pull request to people for now; see PullWorkStops.
type PullWorkStop string

// The stops. Reviewing: a person took Milo's ticket review label off, and until the ticket's content passed
// its review again nothing of the earlier review's work is published either.
const (
	StopCancelled         PullWorkStop = "cancelled"
	StopHeld              PullWorkStop = "held"
	StopReviewing         PullWorkStop = "reviewing"
	StopSuperseded        PullWorkStop = "superseded"
	StopParentUnconfirmed PullWorkStop = "parent_unconfirmed"
	StopEarlierAnalysis   PullWorkStop = "earlier_analysis"
)

// The reasons a person reads for the work Milo leaves undone on a pull request.
const (
	// HeldPullWork is why Milo pauses its own work on a held request's pull request; it continues once the
	// ticket is back.
	HeldPullWork = "티켓이 작업 상태 밖에 있어 요청이 보류 중입니다. 보류가 풀릴 때까지 Milo는 이 PR을 병합하거나 대상 브랜치를 통합하지 않고, 필수 CI를 다시 실행하거나 수정하지 않습니다. 사람은 직접 병합할 수 있습니다."
	// ReviewingPullWork is why Milo leaves its work on a pull request while the ticket is reviewed again after
	// its label was taken off.
	ReviewingPullWork = "티켓의 리뷰됨 라벨이 떼어져 티켓을 다시 리뷰하고 있습니다. 리뷰가 끝날 때까지 Milo는 이 PR에 변경을 게시하거나 병합하지 않고, 대상 브랜치를 통합하거나 필수 CI를 다시 실행·수정하지 않습니다. 사람은 직접 병합할 수 있습니다."
	// UnadmittedPullWork is why Milo leaves the pull request of a request that no longer admits its change to
	// people.
	UnadmittedPullWork = "요청이 취소되었거나, 새 입력 개정·재분석·분해·결정이나 확인 대기로 이 PR을 만든 분석이 더 이상 요청의 현재 분석이 아니어서, Milo가 대상 브랜치 통합과 필수 CI 재실행·수정을 하지 않습니다."
)

// TicketWaits is the part of the tickets feature's rules PullWorkStops reads (ticketshandler.Waits).
type TicketWaits interface {
	// WaitsForTicket reports whether a request starts no new work now: it is held, it is an edit recorded
	// while Milo's ticket review label gated the ticket, or the ticket an event last showed is already outside
	// the adopted profile's selection; a subtask waits while the request it was split from does.
	WaitsForTicket(ctx context.Context, request *cstore.WorkRequest) (bool, error)
}

// PullWorkStops are why Milo, on its own, does nothing more to the open pull request that delivered made for
// its request than read it, judge and show its tier and request its reviews — no merge, target integration, CI
// re-run, CI repair or conflict-resolution round — or none when it may. The request must still stand behind
// the change: it is not cancelled; it is not held by its ticket, nor is its ticket already shown outside the
// selection, which only pauses this work until the ticket is back; it is the newest input revision; a
// subtask's parent revision is confirmed; and it is ready with the very analysis the change was made under. A
// split parent, a request waiting for a decision, an answer or a parent-revision confirmation, and a request
// analysed again therefore get none of it, and a person's own merge is never blocked by it. With draft, the
// change is to be published as a draft for manual review, which a request waiting for analysis or decision
// confirmation under that very analysis still stands behind (see requestshandler.DeliveredUnderCurrentAnalysis).
// Work without a request has nothing to stop it. The stops are in the order above.
func PullWorkStops(ctx context.Context, s platform.StateStore, tickets TicketWaits, delivered *cstore.RunsClass, draft bool) ([]PullWorkStop, error) {
	stops := []PullWorkStop{}
	if delivered.RequestID == nil || *delivered.RequestID == "" {
		return stops, nil
	}
	raw, err := s.Require(ctx, "requests", *delivered.RequestID)
	if err != nil {
		return nil, err
	}
	var request cstore.WorkRequest
	if err := cstore.Decode("requests", raw, &request); err != nil {
		return nil, err
	}
	if request.State == cstore.WorkRequestStateCancelled {
		stops = append(stops, StopCancelled)
	}
	if hold, ok := request.Hold.Get(); ok && hold.Reason == cstore.WorkRequestHoldReasonReview {
		stops = append(stops, StopReviewing)
	} else {
		waits, err := tickets.WaitsForTicket(ctx, &request)
		if err != nil {
			return nil, err
		}
		if waits {
			stops = append(stops, StopHeld)
		}
	}
	successor, err := requestshandler.SuccessorRevision(ctx, s, &request)
	if err != nil {
		return nil, err
	}
	if successor != nil {
		stops = append(stops, StopSuperseded)
	}
	unconfirmed, err := requestshandler.ParentRevisionUnconfirmed(ctx, s, &request)
	if err != nil {
		return nil, err
	}
	if unconfirmed {
		stops = append(stops, StopParentUnconfirmed)
	}
	current, err := requestshandler.DeliveredUnderCurrentAnalysis(ctx, s, delivered, draft)
	if err != nil {
		return nil, err
	}
	if !current {
		stops = append(stops, StopEarlierAnalysis)
	}
	return stops, nil
}

// PullWorkReason is the reason shown for the target integration, CI re-run and repair Milo leaves undone for
// stops: a hold alone pauses the work until the ticket is back, a review after the label was taken off until it
// ends; anything else no longer admits the change at all.
func PullWorkReason(stops []PullWorkStop) string {
	if slices.Contains(stops, StopReviewing) {
		return ReviewingPullWork
	}
	for _, stop := range stops {
		if stop != StopHeld {
			return UnadmittedPullWork
		}
	}
	return HeldPullWork
}
