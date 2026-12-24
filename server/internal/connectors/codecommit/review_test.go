package codecommit

import (
	"context"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
)

func (h *harness) reviewState(t *testing.T, pull *cstore.RemotePull) *source.PullReviewState {
	t.Helper()
	state, err := h.adapter().ReviewState(context.Background(), connection(), credential, pull, []string{pull.HeadSHA})
	if err != nil {
		t.Fatal(err)
	}
	return state
}

func (h *harness) request(t *testing.T, pull *cstore.RemotePull, request source.ReviewRequest, authorize source.Authorize) {
	t.Helper()
	if err := h.adapter().RequestReview(context.Background(), connection(), credential, pull, request, authorize); err != nil {
		t.Fatal(err)
	}
}

const teamRule = `{"Version":"2018-11-08","Statements":[{"Type":"Approvers","NumberOfApprovalsNeeded":1}]}`

func TestKeepsOneMiloApprovalRuleForTheTierAndRemovesOnlyThatRuleOnceNoApprovalIsNeeded(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.pulls[pull.RemoteID].rules.set("team-rule", teamRule)
	reviewers := []source.Reviewer{
		{Identity: "arn:aws:iam::123456789012:user/alice", DisplayName: "alice"},
		{Identity: "arn:aws:iam::123456789012:user/bob", DisplayName: "bob"},
	}
	h.request(t, pull, source.ReviewRequest{Required: 2, Reviewers: reviewers}, allow)
	// The rule content is JSON.stringify of Milo's approvers statement, byte for byte.
	if content := h.repo.pulls[pull.RemoteID].rules.value[tierRule]; content != `{"Version":"2018-11-08","Statements":[{"Type":"Approvers","NumberOfApprovalsNeeded":2,"ApprovalPoolMembers":["arn:aws:iam::123456789012:user/alice","arn:aws:iam::123456789012:user/bob"]}]}` {
		t.Fatalf("rule content = %s", content)
	}
	state := h.reviewState(t, pull)
	if !reflect.DeepEqual(state.Rule, &source.ApprovalRule{Required: 2, Members: []string{reviewers[0].Identity, reviewers[1].Identity}, Overridden: false}) {
		t.Fatalf("rule = %+v", state.Rule)
	}
	if state.Commits == nil || len(state.Commits) != 0 {
		t.Fatalf("commits = %+v", state.Commits)
	}
	h.request(t, pull, source.ReviewRequest{Required: 0, Reviewers: []source.Reviewer{}}, allow)
	if h.reviewState(t, pull).Rule != nil {
		t.Fatal("Milo's rule stayed")
	}
	if h.repo.pulls[pull.RemoteID].rules.value["team-rule"] != teamRule {
		t.Fatal("another rule changed")
	}
}

// The approval count of this case belongs to the approval rules (countApprovals).
func TestReadsARevokedApprovalAsDismissedSoItNeverCounts(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	bob := "arn:aws:iam::123456789012:user/engineering/Bob"
	h.repo.intercept = func(name string, _ map[string]any) (any, error, bool) {
		if name != "GetPullRequestApprovalStates" {
			return nil, nil, false
		}
		return map[string]any{"approvals": []any{
			map[string]any{"userArn": alice, "approvalState": "APPROVE"},
			map[string]any{"userArn": bob, "approvalState": "REVOKE"},
		}}, nil, true
	}
	state := h.reviewState(t, pull)
	head := pull.HeadSHA
	if !reflect.DeepEqual(state.Reviews, []source.PullReview{
		{Identity: alice, State: source.Approved, SHA: &head},
		{Identity: bob, State: source.Dismissed, SHA: &head},
	}) {
		t.Fatalf("reviews = %+v", state.Reviews)
	}
}

func TestRequestsARaisedCountFromFewerReviewersAndRefusesARuleWithoutReviewersBeforeWriting(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	reviewer := source.Reviewer{Identity: "arn:aws:iam::123456789012:user/alice", DisplayName: "alice"}
	h.request(t, pull, source.ReviewRequest{Required: 2, Reviewers: []source.Reviewer{reviewer}}, allow)
	if rule := h.reviewState(t, pull).Rule; !reflect.DeepEqual(rule, &source.ApprovalRule{Required: 2, Members: []string{reviewer.Identity}}) {
		t.Fatalf("rule = %+v", rule)
	}
	// The request comment names the requested reviewers and the approvals needed.
	comments := h.repo.pulls[pull.RemoteID].comments
	if comments[len(comments)-1] != "Milo 리뷰 요청: 필요 승인 2건 · 요청 대상 alice" {
		t.Fatalf("comment = %q", comments[len(comments)-1])
	}
	writes := h.callCount()
	authorize := &counter{}
	err := h.adapter().RequestReview(context.Background(), connection(), credential, pull, source.ReviewRequest{Required: 2, Reviewers: []source.Reviewer{}}, authorize.authorize)
	wantCode(t, err, domain.InvalidInput)
	if authorize.n != 0 || h.callCount() != writes || len(h.repo.pulls[pull.RemoteID].rules.keys) != 1 {
		t.Fatal("a rule without reviewers was sent")
	}
}

func TestSetsOnlyTheApprovalRuleForAWriteThatNamesNobodyAndLeavesARuleInPlaceAsItIs(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	reviewer := source.Reviewer{Identity: "arn:aws:iam::123456789012:user/alice", DisplayName: "alice"}
	comments := len(h.repo.pulls[pull.RemoteID].comments)
	posted := len(h.sent("PostCommentForPullRequest"))
	silent := source.ReviewRequest{Required: 2, Reviewers: []source.Reviewer{reviewer}, Announce: source.Ptr(false)}
	h.request(t, pull, silent, allow)
	if rule := h.reviewState(t, pull).Rule; !reflect.DeepEqual(rule, &source.ApprovalRule{Required: 2, Members: []string{reviewer.Identity}}) {
		t.Fatalf("rule = %+v", rule)
	}
	if len(h.repo.pulls[pull.RemoteID].comments) != comments || len(h.sent("PostCommentForPullRequest")) != posted {
		t.Fatal("a silent request posted a comment")
	}
	// Asking for the same rule again writes no rule; the request comment then names the reviewer.
	rules := func() int {
		return len(h.sent("CreatePullRequestApprovalRule")) + len(h.sent("UpdatePullRequestApprovalRuleContent"))
	}
	written := rules()
	h.request(t, pull, source.ReviewRequest{Required: 2, Reviewers: []source.Reviewer{reviewer}}, allow)
	if rules() != written || !reflect.DeepEqual(h.repo.pulls[pull.RemoteID].comments[comments:], []string{"Milo 리뷰 요청: 필요 승인 2건 · 요청 대상 alice"}) {
		t.Fatalf("comments = %v", h.repo.pulls[pull.RemoteID].comments[comments:])
	}
	// A rule that names nobody and changes nothing sends nothing and asks for no authorization.
	calls := h.callCount()
	authorize := &counter{}
	h.request(t, pull, silent, authorize.authorize)
	if authorize.n != 0 {
		t.Fatal("authorized an unchanged rule")
	}
	for _, c := range h.callsFrom(calls) {
		if c.name == "UpdatePullRequestApprovalRuleContent" {
			t.Fatal("rewrote an unchanged rule")
		}
	}
}

func TestReportsTheApprovalsTheOtherApprovalRulesOfAPullRequestRequireOrUnknownWhenUnreadable(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	read := func() schemaset.Nullable[float64] {
		return h.read(t, source.Target{SourceConnection: connection()}, pull.RemoteID).RequiredApprovals
	}
	if got := read(); got != schemaset.Of(0.0) {
		t.Fatalf("required = %+v", got)
	}
	rules := h.repo.pulls[pull.RemoteID].rules
	rules.set("team-rule", `{"Version":"2018-11-08","Statements":[{"Type":"Approvers","NumberOfApprovalsNeeded":2}]}`)
	// Milo's own rule is not the repository's protection.
	h.request(t, pull, source.ReviewRequest{Required: 1, Reviewers: []source.Reviewer{{Identity: alice, DisplayName: "alice"}}}, allow)
	if got := read(); got != schemaset.Of(2.0) {
		t.Fatalf("required = %+v", got)
	}
	rules.set("odd-rule", `{"Version":"2018-11-08","Statements":[]}`)
	if got := read(); got != schemaset.Null[float64]() {
		t.Fatalf("required = %+v", got)
	}
}

// The approval counts of this case belong to the approval rules (countApprovals); here the commits and
// their authors as the adapter reads them.
func TestListsTheCommitsBehindAPersonsMergeCommit(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	state := h.repo.pulls[pull.RemoteID]
	headTree := h.repo.commits[pull.HeadSHA]
	// Bob's branch from the target base, merged into the Milo branch by Carol.
	bobsTree := headTree.clone()
	bobsTree.set("docs/bob.md", text("bob\n"))
	bobs := h.repo.store(bobsTree, "bob")
	h.repo.parents[bobs] = []string{h.repo.base}
	h.repo.authors[bobs] = "Bob@Example.test"
	mergeTree := h.repo.commits[bobs].clone()
	for _, k := range headTree.keys {
		mergeTree.set(k, headTree.files[k])
	}
	merge := h.repo.store(mergeTree, "carol-merge")
	h.repo.parents[merge] = []string{pull.HeadSHA, bobs}
	h.repo.authors[merge] = "carol@example.test"
	h.repo.setBranch(state.source, merge)
	head := *pull
	head.HeadSHA = merge
	review, err := h.adapter().ReviewState(context.Background(), connection(), credential, &head, []string{pull.HeadSHA})
	if err != nil {
		t.Fatal(err)
	}
	if !review.Complete {
		t.Fatal("the walk was incomplete")
	}
	var got [][2]string
	var parents [][]string
	for _, c := range review.Commits {
		got = append(got, [2]string{c.SHA, *c.AuthorEmail})
		parents = append(parents, c.Parents)
	}
	if !reflect.DeepEqual(got, [][2]string{{merge, "carol@example.test"}, {bobs, "bob@example.test"}}) {
		t.Fatalf("commits = %v", got)
	}
	// Each commit names its parents in order, so a read-back can tell what a commit was written onto.
	if !reflect.DeepEqual(parents, [][]string{{pull.HeadSHA, bobs}, {h.repo.base}}) {
		t.Fatalf("parents = %v", parents)
	}
	h.repo.authors[bobs] = "stranger@example.test"
	strange, err := h.adapter().ReviewState(context.Background(), connection(), credential, &head, []string{pull.HeadSHA})
	if err != nil || *strange.Commits[1].AuthorEmail != "stranger@example.test" {
		t.Fatalf("strange = %+v %v", strange, err)
	}
}

func TestRecognizesOnlyTheTierCommentMiloPostedNotAPastedMarker(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	state := h.repo.pulls[pull.RemoteID]
	state.records = append(state.records, map[string]any{
		"commentId": "pasted", "content": reviewtier.TierCommentMarker + " fake tier low",
		"authorArn": "arn:aws:sts::123456789012:assumed-role/developer/someone",
	})
	if found, err := h.adapter().TierComment(ctx, connection(), credential, pull); err != nil || found != nil {
		t.Fatalf("found = %+v %v", found, err)
	}
	id, err := h.adapter().UpsertTierComment(ctx, connection(), credential, pull, nil, reviewtier.TierCommentMarker+" Milo", allow)
	if err != nil {
		t.Fatal(err)
	}
	found, err := h.adapter().TierComment(ctx, connection(), credential, pull)
	if err != nil || !reflect.DeepEqual(found, &source.TierComment{ID: id, Body: reviewtier.TierCommentMarker + " Milo"}) {
		t.Fatalf("found = %+v %v", found, err)
	}
}

func TestHasNoLabelsToChangeAndNothingToCancel(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.publish(t, h.input(), allow)
	calls := h.callCount()
	authorize := &counter{}
	low := reviewtier.Tier("low")
	wantCode(t, h.adapter().SetTierLabel(ctx, connection(), credential, pull, &low, authorize.authorize), domain.NotReady)
	if err := h.adapter().CancelMerge(ctx, connection(), credential, pull, authorize.authorize); err != nil {
		t.Fatal(err)
	}
	if h.callCount() != calls || authorize.n != 0 {
		t.Fatal("a label or cancel request was sent")
	}
}
