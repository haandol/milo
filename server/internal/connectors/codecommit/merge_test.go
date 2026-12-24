package codecommit

import (
	"context"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
)

func (h *harness) realMerges() []call {
	var out []call
	for _, c := range h.sent("MergePullRequestByFastForward") {
		if c.input["pullRequestId"] != "0" {
			out = append(out, c)
		}
	}
	return out
}

func TestFastForwardsExactlyTheCheckedHeadOnceEveryObservedConditionHolds(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	current := h.read(t, withCI(connection()), pull.RemoteID)
	authorize := &counter{}
	if err := h.adapter().Merge(context.Background(), connection(), credential, current, []string{"orders-ci"}, authorize.authorize); err != nil {
		t.Fatal(err)
	}
	merges := h.realMerges()
	if authorize.n != 1 || len(merges) != 1 || !reflect.DeepEqual(merges[0].input, map[string]any{"pullRequestId": pull.RemoteID, "repositoryName": "orders", "sourceCommitId": pull.HeadSHA}) {
		t.Fatalf("merges = %+v authorized %d", merges, authorize.n)
	}
	if h.repo.branch("main") != pull.HeadSHA || !h.repo.pulls[pull.RemoteID].merged {
		t.Fatal("the head did not land")
	}
}

// The runtime contract assertions of this case belong to the delivery feature.
func TestReportsTheMergeCommitOnlyOnceMergedAndAnswersWhetherAVersionContainsACommit(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	target := withCI(connection())
	open := h.read(t, target, pull.RemoteID)
	if open.State != "open" || open.MergeCommitSHA != nil {
		t.Fatalf("open = %+v", open)
	}
	if err := h.adapter().Merge(ctx, connection(), credential, open, []string{"orders-ci"}, allow); err != nil {
		t.Fatal(err)
	}
	merged := h.read(t, target, pull.RemoteID)
	if merged.State != "merged" || merged.MergeCommitSHA == nil || *merged.MergeCommitSHA != pull.HeadSHA {
		t.Fatalf("merged = %+v", merged)
	}
	h.clearCalls()
	contains := func(version, commit string) (*bool, error) {
		return h.adapter().ContainsCommit(ctx, connection(), credential, version, commit)
	}
	expect := func(version, commit string, want any) {
		t.Helper()
		got, err := contains(version, commit)
		if err != nil || boolPtr(got) != want {
			t.Fatalf("contains(%s, %s) = %v %v, want %v", version, commit, boolPtr(got), err, want)
		}
	}
	expect(pull.HeadSHA, h.repo.base, true)
	expect(h.repo.base, pull.HeadSHA, false)
	expect(pull.HeadSHA, pull.HeadSHA, true)
	expect(pull.HeadSHA, oid("never-pushed"), nil)
	var inputs []map[string]any
	for _, c := range h.sent("GetMergeConflicts") {
		inputs = append(inputs, c.input)
	}
	want := []map[string]any{
		{"repositoryName": "orders", "destinationCommitSpecifier": h.repo.base, "sourceCommitSpecifier": pull.HeadSHA, "mergeOption": "FAST_FORWARD_MERGE"},
		{"repositoryName": "orders", "destinationCommitSpecifier": pull.HeadSHA, "sourceCommitSpecifier": h.repo.base, "mergeOption": "FAST_FORWARD_MERGE"},
		{"repositoryName": "orders", "destinationCommitSpecifier": oid("never-pushed"), "sourceCommitSpecifier": pull.HeadSHA, "mergeOption": "FAST_FORWARD_MERGE"},
	}
	if !reflect.DeepEqual(inputs, want) {
		t.Fatalf("inputs = %v", inputs)
	}
	_, err := contains("main", h.repo.base)
	wantCode(t, err, domain.InvalidInput)
	h.repo.failing["GetMergeConflicts"] = true
	_, err = contains(pull.HeadSHA, h.repo.base)
	wantCode(t, err, domain.ProviderUnavailable)
}

func TestNeverMergesAMovedHeadAMovedTargetFailedCIOrAnOverriddenApprovalRule(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	authorize := &counter{}
	attempt := func(want domain.Code) {
		t.Helper()
		current := h.read(t, withCI(connection()), pull.RemoteID)
		wantCode(t, h.adapter().Merge(ctx, connection(), credential, current, []string{"orders-ci"}, authorize.authorize), want)
	}
	// No CI result for the head yet.
	attempt(domain.NotReady)
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	attempt(domain.NotReady)
	h.repo.build("orders-ci", pull.HeadSHA)
	h.repo.approval.approved, h.repo.approval.overridden = true, true
	attempt(domain.NotReady)
	h.repo.approval.approved, h.repo.approval.overridden = false, false
	attempt(domain.NotReady)
	h.repo.approval.approved = true
	// A human pushes to the pull request branch after Milo observed it.
	observed := h.read(t, withCI(connection()), pull.RemoteID)
	tree := h.repo.commits[pull.HeadSHA].clone()
	tree.set("extra.txt", text("human\n"))
	pushed := h.repo.store(tree, "human")
	h.repo.parents[pushed] = []string{pull.HeadSHA}
	h.repo.setBranch("milo/task-1", pushed)
	wantCode(t, h.adapter().Merge(ctx, connection(), credential, observed, []string{"orders-ci"}, authorize.authorize), domain.Conflict)
	h.repo.setBranch("milo/task-1", pull.HeadSHA)
	// The target moves: the tested commit is no longer a fast-forward of main.
	landedTree := h.repo.commits[h.repo.base].clone()
	landedTree.set("x", text("x"))
	landed := h.repo.store(landedTree, "x")
	h.repo.parents[landed] = []string{h.repo.base}
	h.repo.setBranch("main", landed)
	attempt(domain.Conflict)
	if authorize.n != 0 || len(h.realMerges()) != 0 || h.repo.pulls["1"].merged {
		t.Fatal("a refused merge was sent")
	}
}

func TestReportsALostFastForwardResponseAsUnknownWithoutSendingItAgain(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	current := h.read(t, withCI(connection()), pull.RemoteID)
	h.repo.lose["MergePullRequestByFastForward"] = true
	wantCode(t, h.adapter().Merge(ctx, connection(), credential, current, []string{"orders-ci"}, allow), domain.OutcomeUnknown)
	if len(h.realMerges()) != 1 {
		t.Fatalf("merge sent %d times", len(h.realMerges()))
	}
	if h.read(t, withCI(connection()), pull.RemoteID).State != "merged" {
		t.Fatal("the lost merge did not land")
	}
}
