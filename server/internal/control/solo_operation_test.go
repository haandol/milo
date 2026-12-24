package control

import (
	"strings"
	"testing"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/jsjson"
)

// soloWorld is the pull request of an administered apply-mode project on the provider whose only administrator,
// the operator, requested the change and is made its only active reviewer (identity user:admin); solo operation
// is turned on when solo is set. On CodeCommit the case's tier needs one approval, on GitHub two.
func soloWorld(t *testing.T, provider string, solo bool) (*tdWorld, func()) {
	t.Helper()
	tw := tdNew(t, "shows on "+provider+" that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is back",
		tdOptions{})
	tw.tdCReinstate()
	run := tw.record("runs", textAt(tw.pullRecord(), "runId"))
	tw.edit("requests", textAt(run, "requestId"), func(record *jsjson.Object) { record.Set("initiatorId", "admin") })
	for _, reviewer := range tw.list("reviewers") {
		if textAt(reviewer, "projectId") == tw.project {
			tw.edit("reviewers", textAt(reviewer, "id"), func(record *jsjson.Object) { record.Set("status", "removed") })
		}
	}
	now := float64(tw.clock.Now())
	tw.put("reviewers", jsjson.Obj("id", projectshandler.ReviewerID(tw.project, "admin"), "projectId", tw.project, "revision", 0,
		"createdAt", now, "updatedAt", now, "userId", "admin", "provider", "github", "identity", "user:admin", "displayName", "admin",
		"commitEmails", []any{"admin@example.test"}, "status", "active"))
	if solo {
		tw.edit("projects", tw.project, func(record *jsjson.Object) {
			record.Set("soloOperation", jsjson.Obj("enabled", true, "changedBy", "admin", "changedAt", now))
		})
	}
	// Nobody has reviewed yet.
	tw.source.mu.Lock()
	delete(tw.source.reviews, tw.remote)
	tw.source.mu.Unlock()
	reconciled := tdCReconciling(tw)
	for range 8 {
		if tw.judged() {
			break
		}
		reconciled()
	}
	if !tw.judged() {
		t.Fatal("the pull request was never judged")
	}
	return tw, reconciled
}

func soloRequired(tw *tdWorld) int {
	required, _ := member(tw.pullRecord(), "tierJudgment", "requiredApprovals").(float64)
	return int(required)
}

func soloShown(tw *tdWorld) (applies bool, reason string, shown bool) {
	solo, ok := member(tw.pullRecord(), "approvals", "soloOperation").(*jsjson.Object)
	if !ok {
		return false, "", false
	}
	value, _ := solo.Get("applies")
	applies, _ = value.(bool)
	reason, _ = solo.String("reason")
	return applies, reason, true
}

func TestSoloOperationMergesAMediumPullOnTheOnlyReviewersOwnApprovalOfTheHead(t *testing.T) {
	t.Parallel()
	tw, reconciled := soloWorld(t, "CodeCommit", true)
	if got := soloRequired(tw); got != 1 {
		t.Fatalf("required approvals %d, want 1", got)
	}
	// An approval of an earlier head never counts.
	stale := "0000000000000000000000000000000000000000"
	tw.source.mu.Lock()
	tw.source.reviews[tw.remote] = []sourceport.PullReview{{Identity: "user:admin", State: sourceport.Approved, SHA: &stale}}
	tw.source.mu.Unlock()
	tdCCI(tw, "passed")
	for range 3 {
		reconciled()
	}
	if tw.source.merges() != 0 {
		t.Fatal("merged on an approval of an earlier head")
	}
	if applies, _, shown := soloShown(tw); !shown || !applies {
		t.Fatalf("solo operation not shown as applied: %s", asJSON(member(tw.pullRecord(), "approvals")))
	}
	tw.source.approve(tw.remote, "user:admin")
	for n := 0; n < 8 && tw.source.merges() == 0; n++ {
		reconciled()
	}
	if tw.source.merges() != 1 || textAt(tw.pullRecord(), "mergeState") != "merged" {
		t.Fatalf("%d merges, merge state %s, reasons %q", tw.source.merges(), textAt(tw.pullRecord(), "mergeState"), tdReasons(tw.pullRecord()))
	}
}

func TestWithoutSoloOperationTheRequestersOwnApprovalNeverMerges(t *testing.T) {
	t.Parallel()
	tw, reconciled := soloWorld(t, "CodeCommit", false)
	tw.source.approve(tw.remote, "user:admin")
	tdCCI(tw, "passed")
	for range 4 {
		reconciled()
	}
	if tw.source.merges() != 0 {
		t.Fatal("merged on the requester's own approval")
	}
	if textAt(tw.pullRecord(), "mergeState") != "reviewer_shortage" {
		t.Fatalf("merge state %s, reasons %q", textAt(tw.pullRecord(), "mergeState"), tdReasons(tw.pullRecord()))
	}
	if _, _, shown := soloShown(tw); shown {
		t.Fatal("solo operation shown while off")
	}
}

func TestSoloOperationLeavesAHighPullWaitingWithItsReason(t *testing.T) {
	t.Parallel()
	tw, reconciled := soloWorld(t, "GitHub", true)
	if got := soloRequired(tw); got != 2 {
		t.Fatalf("required approvals %d, want 2", got)
	}
	tw.source.approve(tw.remote, "user:admin")
	tdCCI(tw, "passed")
	for range 4 {
		reconciled()
	}
	if tw.source.merges() != 0 {
		t.Fatal("a high pull merged on one person's approval")
	}
	record := tw.pullRecord()
	if textAt(record, "mergeState") != "reviewer_shortage" || !strings.Contains(tdReasons(record), approval.SoloOneApproval) {
		t.Fatalf("merge state %s, reasons %q", textAt(record, "mergeState"), tdReasons(record))
	}
}

func TestSoloOperationStopsApplyingOnceASecondReviewerIsRegistered(t *testing.T) {
	t.Parallel()
	tw, reconciled := soloWorld(t, "CodeCommit", true)
	for _, reviewer := range tw.list("reviewers") {
		if textAt(reviewer, "projectId") == tw.project && textAt(reviewer, "userId") == "alice" {
			tw.edit("reviewers", textAt(reviewer, "id"), func(record *jsjson.Object) { record.Set("status", "active") })
		}
	}
	tw.source.approve(tw.remote, "user:admin")
	tdCCI(tw, "passed")
	for range 4 {
		reconciled()
	}
	if tw.source.merges() != 0 {
		t.Fatalf("merged on the requester's own approval in a project with a second reviewer: %s", asJSON(member(tw.pullRecord(), "approvals")))
	}
	if applies, reason, shown := soloShown(tw); !shown || applies || reason != approval.SoloOtherReviewer {
		t.Fatalf("solo operation shown as %v %q %v", applies, reason, shown)
	}
	// The second reviewer's approval merges it as always; the solo operation notice holds nothing back.
	tw.source.approve(tw.remote, "user:alice")
	for n := 0; n < 8 && tw.source.merges() == 0; n++ {
		reconciled()
	}
	if tw.source.merges() != 1 {
		t.Fatalf("%d merges, reasons %q", tw.source.merges(), tdReasons(tw.pullRecord()))
	}
}
