package codecommit

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func change(path string, content *string) cstore.FileChange {
	return cstore.FileChange{Path: path, Content: content, Encoding: cstore.Utf8}
}

func (h *harness) input(edit ...func(*source.PublishInput)) source.PublishInput {
	in := source.PublishInput{
		TaskID: "task-1", Branch: "milo/task-1", BaseSHA: h.repo.base,
		Changes: []cstore.FileChange{change("src/order.ts", source.Ptr("export const total = 2\n")), change("README.md", nil)},
		Title:   "Fix total", Body: "Correct the total.", Draft: true,
	}
	for _, e := range edit {
		e(&in)
	}
	return in
}

func (h *harness) publish(t *testing.T, input source.PublishInput, authorize source.Authorize) *cstore.RemotePull {
	t.Helper()
	pull, err := h.adapter().Publish(context.Background(), connection(), credential, input, authorize)
	if err != nil {
		t.Fatal(err)
	}
	return pull
}

func guide(content string) []cstore.FileChange {
	return []cstore.FileChange{change("docs/guide.md", source.Ptr(content))}
}

// land lands another change on main after Milo published and returns the new base commit.
func (h *harness) land(path, content string) string {
	t := h.repo.commits[h.repo.branch("main")].clone()
	t.set(path, text(content))
	moved := h.repo.store(t, "landed:"+path)
	h.repo.parents[moved] = []string{h.repo.branch("main")}
	h.repo.setBranch("main", moved)
	return moved
}

// human is a commit someone else adds on top of parent.
func (h *harness) human(parent string) string {
	t := h.repo.commits[parent].clone()
	t.set("human.txt", text("human\n"))
	commit := h.repo.store(t, "human:"+parent)
	h.repo.parents[commit] = []string{parent}
	return commit
}

// taskWrites are the real writes to the task branch from the call at from on, excluding capability probes.
func (h *harness) taskWrites(from int) []string {
	writes := []string{}
	for _, c := range h.callsFrom(from) {
		in := c.input
		switch {
		case c.name == "CreateUnreferencedMergeCommit" && in["sourceCommitSpecifier"] != zero,
			c.name == "MergeBranchesByFastForward" && in["targetBranch"] == "milo/task-1" && in["sourceCommitSpecifier"] != zero,
			(c.name == "CreateBranch" || c.name == "CreateCommit") && in["branchName"] == "milo/task-1",
			c.name == "UpdatePullRequestTitle" || c.name == "UpdatePullRequestDescription":
			writes = append(writes, c.name)
		case c.name == "CreatePullRequest":
			if targets := list(in["targets"]); len(targets) > 0 && targets[0].(map[string]any)["sourceReference"] == "milo/task-1" {
				writes = append(writes, c.name)
			}
		}
	}
	return writes
}

func (h *harness) fileContent(commit, path string) string {
	e, ok := h.repo.commits[commit].get(path)
	if !ok {
		return "<absent>"
	}
	return string(e.content)
}

func filePaths(pull *cstore.RemotePull) []string {
	paths := []string{}
	for _, f := range pull.Files {
		paths = append(paths, f.Path)
	}
	return paths
}

func TestPublishesOneConditionalCommitAndPullRequestAndIsIdempotent(t *testing.T) {
	h := newHarness(t)
	var order []string
	authorize := &counter{order: &order}
	h.repo.before = func(name string, input map[string]any) error {
		targets := list(input["targets"])
		if input["branchName"] == "milo/task-1" || (len(targets) > 0 && targets[0].(map[string]any)["sourceReference"] == "milo/task-1") {
			order = append(order, name)
		}
		return nil
	}
	first := h.publish(t, h.input(), authorize.authorize)
	// Current authority is rechecked immediately before each write is sent.
	var steps []string
	for _, step := range order {
		if step == "authorize" || strings.HasPrefix(step, "Create") {
			steps = append(steps, step)
		}
	}
	if !reflect.DeepEqual(steps, []string{"authorize", "CreateBranch", "authorize", "CreateCommit", "authorize", "CreatePullRequest"}) {
		t.Fatalf("order = %v", steps)
	}
	h.repo.before = nil
	if first.RemoteID != "1" || !first.Draft || first.Branch != "milo/task-1" || first.BaseBranch != "main" || first.Title != "Draft: Fix total" {
		t.Fatalf("first = %+v", first)
	}
	if first.Labels == nil || len(first.Labels) != 0 || first.Checks == nil || len(first.Checks) != 0 {
		t.Fatalf("labels %v checks %v", first.Labels, first.Checks)
	}
	var files [][3]any
	for _, f := range first.Files {
		files = append(files, [3]any{f.Path, f.Additions, f.Deletions})
	}
	if !reflect.DeepEqual(files, [][3]any{{"README.md", 0.0, 1.0}, {"src/order.ts", 1.0, 1.0}}) {
		t.Fatalf("files = %v", files)
	}
	if first.URL != "https://ap-northeast-1.console.aws.amazon.com/codesuite/codecommit/repositories/orders/pull-requests/1/details?region=ap-northeast-1" {
		t.Fatalf("url = %s", first.URL)
	}
	if authorize.n != 3 {
		t.Fatalf("authorized %d times", authorize.n)
	}
	var commits []map[string]any
	for _, c := range h.sent("CreateCommit") {
		if c.input["branchName"] == "milo/task-1" {
			commits = append(commits, c.input)
		}
	}
	if len(commits) != 1 || commits[0]["parentCommitId"] != h.repo.base {
		t.Fatalf("commits = %v", commits)
	}
	// The provider deduplicates a repeated creation of the same task head by this token.
	token := sha256.Sum256([]byte("task-1:milo/task-1:" + first.HeadSHA))
	for _, c := range h.sent("CreatePullRequest") {
		if targets := list(c.input["targets"]); targets[0].(map[string]any)["sourceReference"] == "milo/task-1" &&
			c.input["clientRequestToken"] != hex.EncodeToString(token[:]) {
			t.Fatalf("client request token = %v", c.input["clientRequestToken"])
		}
	}
	if h.repo.branch("main") != h.repo.base {
		t.Fatal("main moved")
	}
	commitCount := len(h.repo.commits)
	again := h.publish(t, h.input(func(in *source.PublishInput) { in.ExpectedHead, in.Draft = &first.HeadSHA, false }), allow)
	if len(h.repo.commits) != commitCount || again.RemoteID != "1" || again.HeadSHA != first.HeadSHA || again.Draft || again.Title != "Fix total" || len(h.repo.pulls) != 1 {
		t.Fatalf("again = %+v", again)
	}
}

func TestRebuildsTheTestedBaseTreeOnUpdateSoEarlierCandidateEditsAreReverted(t *testing.T) {
	h := newHarness(t)
	first := h.publish(t, h.input(), allow)
	next := h.publish(t, h.input(func(in *source.PublishInput) { in.ExpectedHead, in.Changes = &first.HeadSHA, guide("Guide\n") }), allow)
	if h.fileContent(next.HeadSHA, "README.md") != "# Orders\n" || h.fileContent(next.HeadSHA, "src/order.ts") != "export const total = 1\n" ||
		h.fileContent(next.HeadSHA, "docs/guide.md") != "Guide\n" {
		t.Fatal("the update did not rebuild the tested base tree")
	}
	if !reflect.DeepEqual(filePaths(next), []string{"docs/guide.md"}) {
		t.Fatalf("files = %v", filePaths(next))
	}
}

func TestUpdatesAnOpenPullRequestAfterTheBaseMovedByMergingTheTestedBase(t *testing.T) {
	h := newHarness(t)
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	mark := h.callCount()
	authorize := &counter{}
	next := h.publish(t, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, guide("Guide\n")
	}), authorize.authorize)
	if got := h.taskWrites(mark); !reflect.DeepEqual(got, []string{"CreateUnreferencedMergeCommit", "MergeBranchesByFastForward", "CreateCommit"}) {
		t.Fatalf("writes = %v", got)
	}
	if authorize.n != 3 || next.RemoteID != first.RemoteID || next.BaseSHA != moved || len(h.repo.pulls) != 1 {
		t.Fatalf("next = %+v authorized %d", next, authorize.n)
	}
	// The provider diff starts at the current base: only the candidate path, not the change merged elsewhere.
	if !reflect.DeepEqual(filePaths(next), []string{"docs/guide.md"}) {
		t.Fatalf("files = %v", filePaths(next))
	}
	merge := h.repo.parents[next.HeadSHA][0]
	if !reflect.DeepEqual(h.repo.parents[merge], []string{first.HeadSHA, moved}) {
		t.Fatalf("merge parents = %v", h.repo.parents[merge])
	}
	// The branch moved forward from the published head; nothing was overwritten and main is untouched.
	if !h.repo.ancestor(first.HeadSHA, next.HeadSHA) || h.repo.branch("main") != moved {
		t.Fatal("the branch was overwritten or main moved")
	}
	for path, want := range map[string]string{"other.txt": "merged elsewhere\n", "README.md": "# Orders\n", "src/order.ts": "export const total = 1\n", "docs/guide.md": "Guide\n"} {
		if got := h.fileContent(next.HeadSHA, path); got != want {
			t.Fatalf("%s = %q", path, got)
		}
	}
	// A later update on the same base needs no further merge.
	again := h.callCount()
	third := h.publish(t, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &next.HeadSHA, guide("Guide 2\n")
	}), allow)
	if got := h.taskWrites(again); !reflect.DeepEqual(got, []string{"CreateCommit"}) || !reflect.DeepEqual(h.repo.parents[third.HeadSHA], []string{next.HeadSHA}) {
		t.Fatalf("writes = %v", got)
	}
}

func TestReadsBackAMergedUpdateWhoseCommitResponseWasLostWithExactlyTheCandidatePaths(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	h.repo.lose["CreateCommit"] = true
	mark := h.callCount()
	_, err := h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, guide("Guide\n")
	}), allow)
	wantCode(t, err, domain.OutcomeUnknown)
	n := 0
	for _, w := range h.taskWrites(mark) {
		if w == "CreateCommit" {
			n++
		}
	}
	if n != 1 {
		t.Fatalf("CreateCommit sent %d times", n)
	}
	found, err := h.adapter().FindPull(ctx, withCI(connection()), credential, "milo/task-1")
	if err != nil || found == nil || found.RemoteID != first.RemoteID || found.HeadSHA != h.repo.branch("milo/task-1") {
		t.Fatalf("found = %+v %v", found, err)
	}
	if !reflect.DeepEqual(filePaths(found), []string{"docs/guide.md"}) {
		t.Fatalf("files = %v", filePaths(found))
	}
	snapshot, err := h.adapter().Snapshot(ctx, connection(), credential, found.HeadSHA)
	if err != nil || *fileOf(snapshot, "docs/guide.md").Content != "Guide\n" {
		t.Fatalf("snapshot = %v", err)
	}
}

func TestRefusesTheMergeFastForwardWhenAPersonCommittedToTheBranchMeanwhile(t *testing.T) {
	h := newHarness(t)
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	pushed := ""
	h.repo.before = func(name string, input map[string]any) error {
		if name == "MergeBranchesByFastForward" && input["targetBranch"] == "milo/task-1" && input["sourceCommitSpecifier"] != zero {
			pushed = h.human(first.HeadSHA)
			h.repo.setBranch("milo/task-1", pushed)
		}
		return nil
	}
	mark := h.callCount()
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, guide("Guide\n")
	}), allow)
	wantCode(t, err, domain.Conflict)
	h.repo.before = nil
	if pushed == "" || h.repo.branch("milo/task-1") != pushed {
		t.Fatal("the person's commit was not kept")
	}
	if got := h.taskWrites(mark); !reflect.DeepEqual(got, []string{"CreateUnreferencedMergeCommit", "MergeBranchesByFastForward"}) {
		t.Fatalf("writes = %v", got)
	}
}

func TestRefusesAnUpdateAfterTheBaseMovedWithoutSendingAnythingWhenMergingIsDenied(t *testing.T) {
	h := newHarness(t)
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	h.repo.denied["CreateUnreferencedMergeCommit"] = true
	authorize := &counter{}
	mark := h.callCount()
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, guide("Guide\n")
	}), authorize.authorize)
	wantCode(t, err, domain.ProviderDenied)
	if authorize.n != 0 || len(h.taskWrites(mark)) != 0 || h.repo.branch("milo/task-1") != first.HeadSHA {
		t.Fatal("a denied update sent something")
	}
}

func TestContinuesAFirstPublicationInterruptedAfterItsBranchWasCreatedAtTheBase(t *testing.T) {
	h := newHarness(t)
	h.repo.setBranch("milo/task-1", h.repo.base)
	authorize := &counter{}
	pull := h.publish(t, h.input(), authorize.authorize)
	if got := h.taskWrites(0); !reflect.DeepEqual(got, []string{"CreateCommit", "CreatePullRequest"}) {
		t.Fatalf("writes = %v", got)
	}
	for _, c := range h.sent("CreateCommit") {
		if c.input["branchName"] == "milo/task-1" && c.input["parentCommitId"] != h.repo.base {
			t.Fatalf("commit parent = %v", c.input["parentCommitId"])
		}
	}
	if authorize.n != 2 || pull.RemoteID != "1" || pull.HeadSHA != h.repo.branch("milo/task-1") {
		t.Fatalf("pull = %+v authorized %d", pull, authorize.n)
	}
}

func TestRefusesAMiloBranchHoldingAnotherCommitWithoutAPullRequestBeforeSendingAnything(t *testing.T) {
	h := newHarness(t)
	other := h.human(h.repo.base)
	h.repo.setBranch("milo/task-1", other)
	authorize := &counter{}
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(), authorize.authorize)
	wantCode(t, err, domain.Conflict)
	if authorize.n != 0 || len(h.taskWrites(0)) != 0 || h.repo.branch("milo/task-1") != other || len(h.repo.pulls) != 0 {
		t.Fatal("the refused publication sent something")
	}
}

func TestOpensNoBranchAndSendsNothingForAFirstPublicationThatLeavesTheTestedBaseAsItIs(t *testing.T) {
	h := newHarness(t)
	from := h.callCount()
	authorize := &counter{}
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(func(in *source.PublishInput) {
		in.Changes = []cstore.FileChange{change("src/order.ts", source.Ptr("export const total = 1\n"))}
	}), authorize.authorize)
	wantCode(t, err, domain.NotReady)
	if authorize.n != 0 || len(h.taskWrites(from)) != 0 || !reflect.DeepEqual(h.repo.branches.keys, []string{"main"}) || len(h.repo.pulls) != 0 {
		t.Fatal("an empty publication sent something")
	}
}

func TestRefusesAReplacedRepositoryBeforeAuthorizingOrSendingAPublication(t *testing.T) {
	h := newHarness(t)
	from := h.callCount()
	authorize := &counter{}
	replaced := connection()
	replaced.RepositoryID = "codecommit:" + testOrigin + ":replaced-uuid"
	_, err := h.adapter().Publish(context.Background(), replaced, credential, h.input(), authorize.authorize)
	wantCode(t, err, domain.ProviderDenied)
	if authorize.n != 0 || len(h.taskWrites(from)) != 0 || !reflect.DeepEqual(h.repo.branches.keys, []string{"main"}) || len(h.repo.pulls) != 0 {
		t.Fatal("a replaced repository received a publication")
	}
}

func TestRejectsAMovedBaseOrUnexpectedPullRequestHeadBeforeSendingAnything(t *testing.T) {
	h := newHarness(t)
	authorize := &counter{}
	ctx := context.Background()
	_, err := h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) { in.BaseSHA = strings.Repeat("a", 40) }), authorize.authorize)
	wantCode(t, err, domain.Conflict)
	_, err = h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) { in.ExpectedHead = source.Ptr(strings.Repeat("b", 40)) }), authorize.authorize)
	wantCode(t, err, domain.Conflict)
	if authorize.n != 0 || !reflect.DeepEqual(h.repo.branches.keys, []string{"main"}) {
		t.Fatal("a refused publication sent something")
	}
}

// personReplacesTask closes Milo's pull request of milo/task-1 and opens a person's from the same branch.
func (h *harness) personReplacesTask(t *testing.T) *cstore.RemotePull {
	first := h.publish(t, h.input(), allow)
	milo := h.repo.pulls[first.RemoteID]
	milo.status = "CLOSED"
	theirs := *milo
	theirs.id, theirs.status, theirs.token, theirs.author, theirs.rules = "2", "OPEN", "", alice, newRules()
	h.repo.addPull(&theirs)
	return first
}

func TestListsEveryPullRequestOfABranchTellingTheOneTheRoleSessionMiloAssumesOpened(t *testing.T) {
	h := newHarness(t)
	h.personReplacesTask(t)
	ctx := context.Background()
	pulls, err := h.adapter().BranchPulls(ctx, connection(), credential, "milo/task-1")
	if err != nil || !reflect.DeepEqual(pulls, []source.BranchPull{{RemoteID: "2", Milo: false}, {RemoteID: "1", Milo: true}}) {
		t.Fatalf("pulls = %+v %v", pulls, err)
	}
	none, err := h.adapter().BranchPulls(ctx, connection(), credential, "milo/other")
	if err != nil || none == nil || len(none) != 0 {
		t.Fatalf("other = %+v %v", none, err)
	}
}

func TestUpdatesMilosOwnOpenPullRequestByItsIDWhileAPersonsOneFromItsBranchShowsToo(t *testing.T) {
	for _, status := range []string{"OPEN", "CLOSED"} {
		t.Run(status, func(t *testing.T) {
			h := newHarness(t)
			first := h.publish(t, h.input(), allow)
			h.repo.setBranch("release", h.repo.base)
			milo := h.repo.pulls[first.RemoteID]
			// CodeCommit lists open pull requests first and a newer id first, so it answers the branch with the
			// person's while it is open.
			theirs := *milo
			theirs.id, theirs.dest, theirs.title, theirs.description, theirs.status = "2", "release", "Their own", "Theirs.", status
			theirs.token, theirs.author, theirs.rules, theirs.comments = "", alice, newRules(), nil
			h.repo.addPull(&theirs)
			snapshot := fmt.Sprintf("%+v", theirs)
			onBranch := func() int {
				n := 0
				for _, c := range h.sent("CreateCommit") {
					if c.input["branchName"] == "milo/task-1" {
						n++
					}
				}
				return n
			}
			commits := onBranch()
			mark := h.callCount()
			updated := h.publish(t, h.input(func(in *source.PublishInput) {
				in.ExpectedHead, in.ExpectedPull, in.Changes, in.Title = &first.HeadSHA, &first.RemoteID, guide("Guide\n"), "Fix again"
			}), allow)
			if updated.RemoteID != "1" || updated.State != "open" || updated.Title != "Draft: Fix again" || updated.HeadSHA == first.HeadSHA ||
				h.repo.branch("milo/task-1") != updated.HeadSHA || onBranch() != commits+1 {
				t.Fatalf("updated = %+v", updated)
			}
			var writes []call
			for _, c := range h.callsFrom(mark) {
				if c.name == "UpdatePullRequestTitle" || c.name == "UpdatePullRequestDescription" {
					writes = append(writes, c)
				}
			}
			if len(writes) == 0 {
				t.Fatal("no pull request write")
			}
			for _, w := range writes {
				if w.input["pullRequestId"] != "1" {
					t.Fatalf("wrote to pull request %v", w.input["pullRequestId"])
				}
			}
			if fmt.Sprintf("%+v", *h.repo.pulls["2"]) != snapshot {
				t.Fatal("the person's pull request changed")
			}
		})
	}
}

func TestRefusesAnUpdateOfMilosOwnPullRequestOnceAPersonClosedItAndOpenedTheirOwn(t *testing.T) {
	h := newHarness(t)
	first := h.personReplacesTask(t)
	commits := len(h.taskWrites(0))
	authorize := &counter{}
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(func(in *source.PublishInput) {
		in.ExpectedHead, in.ExpectedPull = &first.HeadSHA, &first.RemoteID
	}), authorize.authorize)
	wantCode(t, err, domain.Conflict)
	if authorize.n != 0 || len(h.taskWrites(0)) != commits || h.repo.branch("milo/task-1") != first.HeadSHA {
		t.Fatal("the refused update sent something")
	}
}

func TestReportsALostPullRequestResponseAsUnknownAndReadsBackTheSingleCreatedPullRequest(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	h.repo.lose["CreatePullRequest"] = true
	_, err := h.adapter().Publish(ctx, connection(), credential, h.input(), allow)
	wantCode(t, err, domain.OutcomeUnknown)
	// The capability probe and the one real request.
	if n := len(h.sent("CreatePullRequest")); n != 2 {
		t.Fatalf("CreatePullRequest sent %d times", n)
	}
	found, err := h.adapter().FindPull(ctx, withCI(connection()), credential, "milo/task-1")
	if err != nil || found.RemoteID != "1" || found.HeadSHA != h.repo.branch("milo/task-1") || !found.Draft || len(h.repo.pulls) != 1 {
		t.Fatalf("found = %+v %v", found, err)
	}
}

func TestReportsALostCommitResponseAsUnknownWithoutResendingTheWrite(t *testing.T) {
	h := newHarness(t)
	h.repo.lose["CreateCommit"] = true
	before := len(h.sent("CreateCommit"))
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(), allow)
	wantCode(t, err, domain.OutcomeUnknown)
	// One capability probe plus exactly one real commit request.
	if n := len(h.sent("CreateCommit")) - before; n != 2 {
		t.Fatalf("CreateCommit sent %d times", n)
	}
	if h.repo.branch("milo/task-1") == h.repo.base || len(h.repo.pulls) != 0 {
		t.Fatal("the lost commit was not written or a pull request was opened")
	}
}

func many() []cstore.FileChange {
	var changes []cstore.FileChange
	for i := 0; i < 101; i++ {
		changes = append(changes, change(fmt.Sprintf("src/generated-%d.ts", i), source.Ptr(fmt.Sprintf("export const value = %d\n", i))))
	}
	return changes
}

func wantLimit(t *testing.T, err error) {
	t.Helper()
	wantCode(t, err, domain.InvalidInput)
	if !source.IsCommitLimitExceeded(err) {
		t.Fatalf("error %v is not a commit limit refusal", err)
	}
}

func TestRefusesACandidatePastCodeCommitsCommitLimitsBeforeWritingAnything(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	authorize := &counter{}
	_, err := h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) { in.Changes = many() }), authorize.authorize)
	wantLimit(t, err)
	large := []cstore.FileChange{{Path: "assets/large.bin", Content: source.Ptr(base64.StdEncoding.EncodeToString(make([]byte, 6*1024*1024+1))), Encoding: cstore.Base64}}
	_, err = h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) { in.Changes = large }), authorize.authorize)
	wantLimit(t, err)
	// Only reads and the capability probe went out: no branch, commit or pull request was written.
	if authorize.n != 0 || len(h.taskWrites(0)) != 0 || len(h.repo.pulls) != 0 || h.repo.branch("milo/task-1") != "" {
		t.Fatal("a refused commit wrote something")
	}
}

func TestRefusesAnUpdatePastTheCommitLimitOnABranchBehindTheBaseBeforeMergingTheBaseIn(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	first := h.publish(t, h.input(), allow)
	moved := h.land("other.txt", "merged elsewhere\n")
	mark := h.callCount()
	authorize := &counter{}
	_, err := h.adapter().Publish(ctx, connection(), credential, h.input(func(in *source.PublishInput) {
		in.BaseSHA, in.ExpectedHead, in.Changes = moved, &first.HeadSHA, many()
	}), authorize.authorize)
	wantLimit(t, err)
	// Nothing was written: the branch still points at the published head.
	if len(h.taskWrites(mark)) != 0 || authorize.n != 0 || h.repo.branch("milo/task-1") != first.HeadSHA {
		t.Fatal("a refused update wrote something")
	}
	// Within the limit, the same behind branch is merged with the base and updated.
	updated := h.publish(t, h.input(func(in *source.PublishInput) { in.BaseSHA, in.ExpectedHead = moved, &first.HeadSHA }), allow)
	if updated.HeadSHA == first.HeadSHA {
		t.Fatal("the behind branch was not updated")
	}
}

func TestReportsCodeCommitsRefusalOfACommitPastItsLimitsAsRefused(t *testing.T) {
	h := newHarness(t)
	h.repo.before = func(name string, _ map[string]any) error {
		if name == "CreateCommit" {
			return fail("MaximumFileEntriesExceededException")
		}
		return nil
	}
	_, err := h.adapter().Publish(context.Background(), connection(), credential, h.input(), allow)
	wantLimit(t, err)
	if len(h.repo.pulls) != 0 {
		t.Fatal("a pull request was opened")
	}
}
