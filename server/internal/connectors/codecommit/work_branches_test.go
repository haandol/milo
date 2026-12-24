package codecommit

import (
	"context"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
)

// refuseOutsideWorkBranches stands in for a delegation role that denies every ref write whose ref is not a
// milo/ work branch, or that names no ref, the way IAM judges codecommit:References. It returns the refused calls.
func refuseOutsideWorkBranches(h *harness) *[]string {
	refused := []string{}
	h.repo.before = func(name string, input map[string]any) error {
		key := ""
		switch name {
		case "CreateBranch", "CreateCommit", "DeleteBranch", "PutFile", "DeleteFile":
			key = "branchName"
		case "MergeBranchesByFastForward", "MergeBranchesBySquash", "MergeBranchesByThreeWay":
			key = "targetBranch"
		default:
			return nil
		}
		ref, _ := input[key].(string)
		if !strings.HasPrefix(ref, "milo/") {
			refused = append(refused, name+" "+ref)
			return fail("AccessDeniedException")
		}
		return nil
	}
	return &refused
}

func TestSendsEveryBranchWriteToAWorkBranchSoARoleRefusingOtherRefsKeepsEveryCapability(t *testing.T) {
	h := newHarness(t)
	refused := refuseOutsideWorkBranches(h)

	result := mustProbe(t, h.adapter(), ciTarget())
	if got := capsOf(result.Capabilities); got != (caps{true, true, true, true, true}) {
		t.Fatalf("capabilities = %+v", got)
	}

	// A first publication, then an update after the base moved: the merge of the tested base and its
	// fast-forward, the permission probes before them, and the commit all go to the work branch.
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	next := h.publish(t, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, guide("Guide\n")
	}), allow)
	if next.RemoteID != first.RemoteID || !h.repo.ancestor(first.HeadSHA, next.HeadSHA) || h.repo.branch("main") != moved {
		t.Fatalf("next = %+v", next)
	}
	if len(*refused) != 0 {
		t.Fatalf("refused writes = %v", *refused)
	}
	for _, name := range []string{"CreateBranch", "CreateCommit", "DeleteBranch", "MergeBranchesByFastForward"} {
		for _, c := range h.sent(name) {
			branch, _ := c.input["branchName"].(string)
			if name == "MergeBranchesByFastForward" {
				branch, _ = c.input["targetBranch"].(string)
			}
			if !strings.HasPrefix(branch, "milo/") {
				t.Fatalf("%s went to %q", name, branch)
			}
		}
	}
}

func TestMovesTheBaseBranchOnlyByThePullRequestMergeUnderARoleRefusingOtherRefs(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	refused := refuseOutsideWorkBranches(h)
	h.repo.build("orders-ci", pull.HeadSHA)
	current := h.read(t, withCI(connection()), pull.RemoteID)
	if err := h.adapter().Merge(context.Background(), connection(), credential, current, []string{"orders-ci"}, allow); err != nil {
		t.Fatal(err)
	}
	if h.repo.branch("main") != pull.HeadSHA || !h.repo.pulls[pull.RemoteID].merged || len(*refused) != 0 {
		t.Fatalf("main = %s, refused = %v", h.repo.branch("main"), *refused)
	}
}

func TestClosesACanaryPullRequestAndDeletesItsWorkBranchUnderARoleRefusingOtherRefs(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	refused := refuseOutsideWorkBranches(h)
	gone, err := h.adapter().ClosePull(context.Background(), connection(), credential, pull, allow)
	if err != nil || !gone || len(*refused) != 0 {
		t.Fatalf("gone = %v, err = %v, refused = %v", gone, err, *refused)
	}
	if h.repo.branch(pull.Branch) != "" || h.repo.branch("main") != h.repo.base {
		t.Fatal("the branch stayed or the base moved")
	}
}
