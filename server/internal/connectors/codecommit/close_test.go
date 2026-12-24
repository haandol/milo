package codecommit

import (
	"context"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
)

func TestClosesAnOpenPullRequestUnmergedAndDeletesItsBranch(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	authorize := &counter{}
	gone, err := h.adapter().ClosePull(context.Background(), connection(), credential, pull, authorize.authorize)
	if err != nil || !gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	state := h.repo.pulls[pull.RemoteID]
	if state.status != "CLOSED" || state.merged {
		t.Fatalf("pull = %+v", state)
	}
	if h.repo.branch(pull.Branch) != "" || h.repo.branch("main") != h.repo.base {
		t.Fatal("the branch stayed or the target moved")
	}
	if authorize.n != 2 || len(h.realMerges()) != 0 {
		t.Fatalf("authorized %d, merges %v", authorize.n, h.realMerges())
	}
	closes := h.sent("UpdatePullRequestStatus")
	if len(closes) != 1 || !reflect.DeepEqual(closes[0].input, map[string]any{"pullRequestId": pull.RemoteID, "pullRequestStatus": "CLOSED"}) {
		t.Fatalf("closes = %+v", closes)
	}
}

func TestClosingAgainSendsNothingAndKeepsABranchAPersonMoved(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	moved := h.human(pull.HeadSHA)
	h.repo.setBranch(pull.Branch, moved)
	gone, err := h.adapter().ClosePull(ctx, connection(), credential, pull, allow)
	if err != nil || gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	if h.repo.branch(pull.Branch) != moved || len(h.sent("DeleteBranch")) != 0 {
		t.Fatal("a branch a person moved was deleted")
	}
	h.clearCalls()
	h.repo.setBranch(pull.Branch, pull.HeadSHA)
	if gone, err = h.adapter().ClosePull(ctx, connection(), credential, pull, allow); err != nil || !gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	if len(h.sent("UpdatePullRequestStatus")) != 0 || len(h.sent("DeleteBranch")) != 1 {
		t.Fatalf("a closed pull request was closed again: %v", h.sent("UpdatePullRequestStatus"))
	}
	h.clearCalls()
	if gone, err = h.adapter().ClosePull(ctx, connection(), credential, pull, allow); err != nil || !gone {
		t.Fatalf("gone = %v, err = %v", gone, err)
	}
	if len(h.sent("UpdatePullRequestStatus"))+len(h.sent("DeleteBranch")) != 0 {
		t.Fatal("a finished cleanup wrote again")
	}
}

func TestNeverClosesAMergedPullRequestAndReportsARefusedClose(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	current := h.read(t, withCI(connection()), pull.RemoteID)
	if err := h.adapter().Merge(ctx, connection(), credential, current, []string{"orders-ci"}, allow); err != nil {
		t.Fatal(err)
	}
	_, err := h.adapter().ClosePull(ctx, connection(), credential, pull, allow)
	wantCode(t, err, domain.Conflict)
	if h.repo.branch(pull.Branch) == "" {
		t.Fatal("a merged pull request's branch was deleted")
	}

	h = newHarness(t)
	pull = h.ready(t)
	h.repo.denied["UpdatePullRequestStatus"] = true
	if _, err := h.adapter().ClosePull(ctx, connection(), credential, pull, allow); err == nil {
		t.Fatal("a denied close succeeded")
	}
	if h.repo.pulls[pull.RemoteID].status != "OPEN" || h.repo.branch(pull.Branch) == "" {
		t.Fatal("a denied close changed the repository")
	}
	refused := &counter{err: domain.NewError(domain.Forbidden)}
	_, err = h.adapter().ClosePull(ctx, connection(), credential, pull, refused.authorize)
	wantCode(t, err, domain.Forbidden)
	if h.repo.pulls[pull.RemoteID].status != "OPEN" {
		t.Fatal("a close was sent without authority")
	}
}
