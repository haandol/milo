// Package reviewhandler holds the review feature's services: the durable review targets of finished work and
// the evidence each review reads, the admission of a review, the exact targets a proposal binds, and the rules
// that decide when a tier write or a merge Milo sent is read back.
package reviewhandler

import (
	"slices"
	"strings"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// MergeStopped is why Milo does not merge a change its request no longer stands behind, for each stop of
// deliveryhandler.PullWorkStops.
var MergeStopped = map[deliveryhandler.PullWorkStop]string{
	deliveryhandler.StopCancelled:         "원본 요청이 취소되었습니다.",
	deliveryhandler.StopHeld:              deliveryhandler.HeldPullWork,
	deliveryhandler.StopReviewing:         deliveryhandler.ReviewingPullWork,
	deliveryhandler.StopSuperseded:        "같은 요청의 새 입력 개정이 있어 이 변경을 자동으로 병합하지 않습니다.",
	deliveryhandler.StopParentUnconfirmed: "상위 요청의 새 입력 개정을 담당자가 확인하기 전에는 이 하위 작업의 변경을 자동으로 병합하지 않습니다.",
	deliveryhandler.StopEarlierAnalysis:   requestshandler.EarlierAnalysis,
}

// UnsettledTierWrite reports whether the operation is a tier write Milo sent that may have put a tier label,
// tier comment or review request on a pull request Milo does not record it on: one whose outcome is unknown,
// one still sent by an invocation that has surely ended (at now), or one the provider confirmed whose pull
// request record was never written (unrecorded). Reading it back settles what it left there. A write that
// cannot have reached the provider (see projectshandler.MayHaveApplied) left nothing.
func UnsettledTierWrite(operation *cstore.Operation, now float64) bool {
	if _, ok := operation.TierWrite.Get(); !ok || !projectshandler.MayHaveApplied(operation) {
		return false
	}
	switch operation.State {
	case cstore.OperationStateConfirmed:
		return operation.Unrecorded != nil && *operation.Unrecorded
	case cstore.OperationStateUnknown:
		return true
	case cstore.OperationStateSent:
		return operation.TransmissionStarted && now-operation.UpdatedAt >= ports.StoppedAdmissionMS
	}
	return false
}

// UnclearMerge reports whether the operation is a merge of the pull request pullID whose outcome is unclear
// (sent or unknown); with head (non-nil), one of that head.
func UnclearMerge(operation *cstore.Operation, pullID string, head *string) bool {
	return operation.Kind == cstore.Merge && operation.TargetID == pullID &&
		slices.Contains([]cstore.OperationState{cstore.OperationStateSent, cstore.OperationStateUnknown}, operation.State) &&
		(head == nil || strings.HasPrefix(operation.Key, deliveryhandler.HeadKeyPrefix(pullID, *head)))
}
