package codecommit

import (
	"context"
	"reflect"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func (h *harness) ready(t *testing.T) *cstore.RemotePull {
	t.Helper()
	return h.publish(t, h.input(func(in *source.PublishInput) { in.Draft = false }), allow)
}

func (h *harness) read(t *testing.T, target source.Target, id string) *cstore.RemotePull {
	t.Helper()
	pull, err := h.adapter().Pull(context.Background(), target, credential, id)
	if err != nil {
		t.Fatal(err)
	}
	return pull
}

func TestReadsCIOnlyFromACompletedBuildOfTheExactHeadInARegisteredProject(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	read := func() []cstore.CiCheck { return h.read(t, withCI(connection()), pull.RemoteID).Checks }
	// A notification or another project's build of the same commit is not the registered CI.
	h.repo.build("other-ci", pull.HeadSHA)
	base := h.repo.base
	if got := read(); !reflect.DeepEqual(got, []cstore.CiCheck{{Name: "orders-ci", HeadSHA: pull.HeadSHA, BaseSHA: &base, Status: "pending", Trusted: true, Enforced: true}}) {
		t.Fatalf("checks = %+v", got)
	}
	h.repo.build("orders-ci", h.repo.base)
	if read()[0].Status != "pending" {
		t.Fatal("a build of another commit counted")
	}
	h.repo.build("orders-ci", pull.HeadSHA, "IN_PROGRESS", false)
	if read()[0].Status != "pending" {
		t.Fatal("a running build did not read as pending")
	}
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	if read()[0].Status != "failed" {
		t.Fatal("a failed build did not read as failed")
	}
	h.repo.build("orders-ci", pull.HeadSHA)
	// Each build is one execution: a re-run is a new build with its own id.
	if got := read(); !reflect.DeepEqual(got, []cstore.CiCheck{{Name: "orders-ci", HeadSHA: pull.HeadSHA, BaseSHA: &base, Status: "passed", Trusted: true, Enforced: true, Execution: schemaset.Of("orders-ci:4")}}) {
		t.Fatalf("checks = %+v", got)
	}
	// Without a registered project no CI is read at all.
	if got := h.read(t, source.Target{SourceConnection: connection()}, pull.RemoteID).Checks; got == nil || len(got) != 0 {
		t.Fatalf("checks = %+v", got)
	}
	h.repo.failing["ListBuildsForProject"] = true
	if got := read()[0]; got.Status != "unknown" || got.Trusted {
		t.Fatalf("check = %+v", got)
	}
}

func TestTreatsAStoppedTimedOutOrFaultBuildOfTheExactHeadAsFailedCI(t *testing.T) {
	for _, status := range []string{"STOPPED", "TIMED_OUT", "FAULT"} {
		t.Run(status, func(t *testing.T) {
			h := newHarness(t)
			pull := h.ready(t)
			h.repo.build("orders-ci", pull.HeadSHA, status)
			read := h.read(t, withCI(connection()), pull.RemoteID)
			if len(read.Checks) != 1 || read.Checks[0].Name != "orders-ci" || read.Checks[0].Status != "failed" || !read.Checks[0].Trusted {
				t.Fatalf("checks = %+v", read.Checks)
			}
			if domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
				t.Fatal("failed CI passed")
			}
		})
	}
}

func TestReadsTheFailureTextOfTheNewestFailedBuildOfTheHeadForARepairRound(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	target := withCI(connection())
	b := h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	b.phases = []phase{
		{phaseType: "INSTALL", phaseStatus: "SUCCEEDED"},
		{phaseType: "BUILD", phaseStatus: "FAILED", contexts: []phaseContext{{statusCode: "COMMAND_EXECUTION_ERROR", message: "Error while executing command: npm test"}}},
	}
	read := h.read(t, target, pull.RemoteID)
	failures, err := h.adapter().CIFailures(ctx, connection(), credential, read, []string{"orders-ci", "other-ci"})
	if err != nil || !reflect.DeepEqual(failures, []source.CIFailure{{Name: "orders-ci", Text: "orders-ci FAILED\nBUILD FAILED\nCOMMAND_EXECUTION_ERROR Error while executing command: npm test"}}) {
		t.Fatalf("failures = %+v %v", failures, err)
	}
	// A passing newest build has no failure text, and an unreadable build list gives none.
	h.repo.build("orders-ci", pull.HeadSHA)
	if failures, err := h.adapter().CIFailures(ctx, connection(), credential, read, []string{"orders-ci"}); err != nil || len(failures) != 0 {
		t.Fatalf("failures = %+v %v", failures, err)
	}
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	h.repo.failing["ListBuildsForProject"] = true
	if failures, err := h.adapter().CIFailures(ctx, connection(), credential, read, []string{"orders-ci"}); err != nil || len(failures) != 0 {
		t.Fatalf("failures = %+v %v", failures, err)
	}
}

func TestStartsEachRequiredCodeBuildProjectAgainForExactlyTheHeadOnlyWithAuthority(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	read := h.read(t, withCI(connection()), pull.RemoteID)
	var started []map[string]any
	h.repo.intercept = func(name string, input map[string]any) (any, error, bool) {
		if name != "StartBuild" {
			return nil, nil, false
		}
		started = append(started, input)
		return map[string]any{"build": map[string]any{"id": "orders-ci:2"}}, nil, true
	}
	authorize := &counter{}
	// A project the pull request's required checks do not name is never started.
	rerun, err := h.adapter().RerunChecks(ctx, connection(), credential, read, []string{"orders-ci", "other-ci"}, authorize.authorize)
	if err != nil || !reflect.DeepEqual(rerun, []string{"orders-ci"}) {
		t.Fatalf("rerun = %v %v", rerun, err)
	}
	if !reflect.DeepEqual(started, []map[string]any{{"projectName": "orders-ci", "sourceVersion": pull.HeadSHA}}) || authorize.n != 1 {
		t.Fatalf("started %v authorized %d", started, authorize.n)
	}
	started = nil
	_, err = h.adapter().RerunChecks(ctx, connection(), credential, read, []string{"orders-ci"}, func(context.Context) error {
		return domain.NewError(domain.Forbidden)
	})
	wantCode(t, err, domain.Forbidden)
	if len(started) != 0 {
		t.Fatal("started without authority")
	}
}

func TestLetsANewerFailedBuildOfTheHeadOverrideAnOlderSuccessOfTheSameCommit(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	read := h.read(t, withCI(connection()), pull.RemoteID)
	if read.Checks[0].Status != "failed" || domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
		t.Fatalf("checks = %+v", read.Checks)
	}
}

func TestReportsCIUnknownWhenTheNewestListedBuildOfTheHeadCannotBeRead(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	target := withCI(connection())
	h.repo.build("orders-ci", pull.HeadSHA)
	h.repo.build("orders-ci", pull.HeadSHA, "FAILED")
	h.repo.unreadable["orders-ci:2"] = true
	hidden := h.read(t, target, pull.RemoteID)
	if hidden.Checks[0].Name != "orders-ci" || hidden.Checks[0].Status != "unknown" || domain.ExternalChecksPassed([]string{"orders-ci"}, hidden) {
		t.Fatalf("checks = %+v", hidden.Checks)
	}
	// An unreadable build older than the newest readable build of the head hides nothing.
	h.repo.build("orders-ci", pull.HeadSHA)
	h.repo.unreadable = map[string]bool{"orders-ci:1": true}
	newest := h.read(t, target, pull.RemoteID)
	if newest.Checks[0].Status != "passed" || !newest.Checks[0].Trusted {
		t.Fatalf("checks = %+v", newest.Checks)
	}
	// Without a readable build of the head, an unreadable one may be it: unknown, not pending.
	h.repo.unreadable["orders-ci:2"], h.repo.unreadable["orders-ci:3"] = true, true
	none := h.read(t, target, pull.RemoteID)
	if none.Checks[0].Status != "unknown" || domain.ExternalChecksPassed([]string{"orders-ci"}, none) {
		t.Fatalf("checks = %+v", none.Checks)
	}
}

// Without the head's commit time, three pages are read and a longer list leaves CI unknown.
func TestFollowsBuildPagesUpToThreeAndReportsCIUnknownWhenTheListIsLongerAndTheCommitTimeIsUnknown(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	target := withCI(connection())
	h.repo.build("orders-ci", pull.HeadSHA)
	// 150 newer builds of other commits push the head build onto the second page.
	for i := 0; i < 150; i++ {
		h.repo.build("orders-ci", oid("newer-"+itoa(i)))
	}
	h.clearCalls()
	second := h.read(t, target, pull.RemoteID)
	if second.Checks[0].Status != "passed" || !second.Checks[0].Trusted || !domain.ExternalChecksPassed([]string{"orders-ci"}, second) {
		t.Fatalf("checks = %+v", second.Checks)
	}
	var inputs []map[string]any
	for _, c := range h.sent("ListBuildsForProject") {
		inputs = append(inputs, c.input)
	}
	if !reflect.DeepEqual(inputs, []map[string]any{{"projectName": "orders-ci"}, {"projectName": "orders-ci", "nextToken": "100"}}) {
		t.Fatalf("list inputs = %v", inputs)
	}
	var sizes []int
	for _, c := range h.sent("BatchGetBuilds") {
		sizes = append(sizes, len(list(c.input["ids"])))
	}
	if !reflect.DeepEqual(sizes, []int{100, 51}) {
		t.Fatalf("batch sizes = %v", sizes)
	}
	// 200 more push it past the three pages Milo reads without the commit time; its absence is not established.
	for i := 0; i < 200; i++ {
		h.repo.build("orders-ci", oid("newest-"+itoa(i)))
	}
	h.clearCalls()
	truncated := h.read(t, target, pull.RemoteID)
	if truncated.Checks[0].Status != "unknown" || domain.ExternalChecksPassed([]string{"orders-ci"}, truncated) {
		t.Fatalf("checks = %+v", truncated.Checks)
	}
	listed := h.sent("ListBuildsForProject")
	if len(listed) != 3 {
		t.Fatalf("listed %d pages", len(listed))
	}
	for _, c := range listed {
		if _, ok := c.input["sortOrder"]; ok {
			t.Fatal("sent a sort order")
		}
	}
}

// builds adds count builds of other commits to the project, each starting at start plus its place in ms.
func (h *harness) builds(project, name string, count int, start int64) {
	for i := 0; i < count; i++ {
		h.repo.build(project, oid(name+"-"+itoa(i))).startTime = start + int64(i)
	}
}

// pages are the build list pages the last read listed.
func (h *harness) pages() int { return len(h.sent("ListBuildsForProject")) }

// A shared CodeBuild project can push the head's build past the first three pages while its pull request waits:
// the list is followed while its builds started after the head was committed.
func TestFollowsBuildPagesPastThreeWhileTheyStartedAfterTheHeadCommit(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	target := withCI(connection())
	committed := int64(1_800_000_000_000)
	h.repo.committed[pull.HeadSHA] = committed / 1000
	h.builds("orders-ci", "older", 150, committed-3*60*60*1000)
	h.repo.build("orders-ci", pull.HeadSHA).startTime = committed + 60*1000
	h.builds("orders-ci", "newer", 400, committed+2*60*1000)
	h.clearCalls()
	read := h.read(t, target, pull.RemoteID)
	if read.Checks[0].Status != "passed" || !domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
		t.Fatalf("checks = %+v", read.Checks)
	}
	if h.pages() != 5 {
		t.Fatalf("listed %d pages, want the five up to the head's build", h.pages())
	}
}

// Without a build of the head, the list ends at the first page with a build that started more than the
// allowed clock skew before the head was committed: the head has no build yet, so its CI is pending.
func TestEndsTheBuildListAtBuildsOlderThanTheHeadCommit(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	target := withCI(connection())
	committed := int64(1_800_000_000_000)
	h.repo.committed[pull.HeadSHA] = committed / 1000
	h.builds("orders-ci", "older", 250, committed-3*60*60*1000)
	// Started before the committer date, but within the skew a committer's clock may have.
	h.builds("orders-ci", "skewed", 100, committed-30*60*1000)
	h.builds("orders-ci", "newer", 300, committed)
	h.clearCalls()
	read := h.read(t, target, pull.RemoteID)
	if c := read.Checks[0]; c.Status != "pending" || !c.Trusted || domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
		t.Fatalf("checks = %+v", read.Checks)
	}
	if h.pages() != 5 {
		t.Fatalf("listed %d pages, want five: three of newer builds, the skewed ones and the first older ones", h.pages())
	}
}

// However old the head's commit, at most twenty pages are read; a longer list leaves CI unknown.
func TestReportsCIUnknownPastTwentyBuildPages(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	target := withCI(connection())
	committed := int64(1_800_000_000_000)
	h.repo.committed[pull.HeadSHA] = committed / 1000
	h.repo.build("orders-ci", pull.HeadSHA).startTime = committed
	h.builds("orders-ci", "newer", 2000, committed+1000)
	h.clearCalls()
	read := h.read(t, target, pull.RemoteID)
	if c := read.Checks[0]; c.Status != "unknown" || domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
		t.Fatalf("checks = %+v", read.Checks)
	}
	if h.pages() != 20 {
		t.Fatalf("listed %d pages, want twenty", h.pages())
	}
}

func TestReportsCIUnknownAndUntrustedWhenBuildDetailsCannotBeRead(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	h.repo.failing["BatchGetBuilds"] = true
	read := h.read(t, withCI(connection()), pull.RemoteID)
	if c := read.Checks[0]; c.Status != "unknown" || c.Trusted || c.Enforced || domain.ExternalChecksPassed([]string{"orders-ci"}, read) {
		t.Fatalf("checks = %+v", read.Checks)
	}
}

// The runtime contract and reviewedPull assertions of this case belong to the delivery feature.
func TestHandsAPullRequestAndSnapshotOnForSemanticAssessment(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	read := h.read(t, withCI(connection()), pull.RemoteID)
	if upToDate, ok := read.UpToDate.Get(); !ok || !upToDate {
		t.Fatalf("upToDate = %+v", read.UpToDate)
	}
	if _, err := h.adapter().Snapshot(context.Background(), connection(), credential, h.repo.base); err != nil {
		t.Fatal(err)
	}
}

func TestBindsCIToTheCurrentTargetOnlyWhileTheHeadContainsTheTargetTip(t *testing.T) {
	h := newHarness(t)
	pull := h.ready(t)
	h.repo.build("orders-ci", pull.HeadSHA)
	current := h.read(t, withCI(connection()), pull.RemoteID)
	if upToDate, _ := current.UpToDate.Get(); !upToDate {
		t.Fatal("a fresh head is not up to date")
	}
	// Another change lands on main; the tested commit no longer contains the target tip.
	tree := h.repo.commits[h.repo.base].clone()
	tree.set("other.txt", text("other\n"))
	moved := h.repo.store(tree, "landed")
	h.repo.parents[moved] = []string{h.repo.base}
	h.repo.setBranch("main", moved)
	behind := h.read(t, withCI(connection()), pull.RemoteID)
	if upToDate, ok := behind.UpToDate.Get(); !ok || upToDate || behind.BaseSHA != moved {
		t.Fatalf("behind = %+v", behind)
	}
	if c := behind.Checks[0]; c.Status != "passed" || c.BaseSHA != nil {
		t.Fatalf("check = %+v", c)
	}
}
