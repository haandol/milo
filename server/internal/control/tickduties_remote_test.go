package control

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"sync"
	"testing"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The tick duties of tests/dispatch-tick-duties.test.ts on remote writes and ends: integration commits and merge
// queue cancellations whose answer was lost, work whose end could not be confirmed, and pull requests of a project
// left without an administrator or closed and reopened by a person.

// tdCOperations are the states of the project's write receipts of the kind, in store order.
func (tw *tdWorld) tdCOperations(kind string) []string {
	var out []string
	for _, operation := range tw.list("operations") {
		if textAt(operation, "projectId") == tw.project && textAt(operation, "kind") == kind {
			out = append(out, textAt(operation, "state"))
		}
	}
	return out
}

// tdCOperation is the project's one write receipt of the kind.
func (tw *tdWorld) tdCOperation(kind string) *jsjson.Object {
	tw.t.Helper()
	var found []*jsjson.Object
	for _, operation := range tw.list("operations") {
		if textAt(operation, "projectId") == tw.project && textAt(operation, "kind") == kind {
			found = append(found, operation)
		}
	}
	if len(found) != 1 {
		tw.t.Fatalf("%d %s receipts, want one", len(found), kind)
	}
	return found[0]
}

func tdCFailing(code domain.Code) tdAround {
	return func([]any, func() (any, error)) (any, error) { return nil, domain.NewError(code) }
}

// tdCSettling counts the loop's read-backs of unclear integration commits (a spy on f.delivery.settleCommit).
type tdCSettling struct {
	controlhandler.Delivery
	mu    sync.Mutex
	calls int
}

func (d *tdCSettling) SettleCommit(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error) {
	d.mu.Lock()
	d.calls++
	d.mu.Unlock()
	return d.Delivery.SettleCommit(ctx, actor, projectID, id)
}

// tdCLostIntegration is the case's delivered change whose target moved and whose integration commit's answer and
// first read were lost, as the seeded state holds it. The provider applied it: the pull request's head, as the
// provider answered the case's first read of it (a pull or branch read; the shared seed reads only the former),
// holds the integrated tree on the moved target. landed is "" when no read of the case was answered.
func tdCLostIntegration(t *testing.T, name string) (*tdWorld, *jsjson.Object, string) {
	tw := tdNew(t, name, tdOptions{})
	receipt := tw.tdCOperation("integrate")
	tdMatch(t, "the integration receipt", receipt, `{"state":"unknown","transmissionStarted":true}`)
	landed := ""
	for _, call := range tw.rec.Calls {
		for _, port := range call.Ports {
			if port.Port != "source" || (port.Operation != "pull" && port.Operation != "findPull") || port.Failure != nil {
				continue
			}
			var pull cstore.RemotePull
			if json.Unmarshal(port.Answer, &pull) == nil && pull.RemoteID == tw.remote && landed == "" {
				landed = pull.HeadSHA
				if call.Before == tw.first.Before {
					tw.source.setPull(&pull)
				}
			}
		}
	}
	if landed == tw.head {
		t.Fatal("the provider's head is the delivered one, not the integration")
	}
	if landed != "" {
		if got := tw.source.pull(tw.remote).HeadSHA; got != landed {
			t.Fatalf("the provider shows %s, want the landed %s", got, landed)
		}
		// As the fixture's publication of the integration left them: the landed head on the delivered head and
		// the moved target, and the moved target on the base.
		tw.source.mu.Lock()
		tw.source.parents[landed] = []string{tw.head, tw.source.branchSHA}
		if _, ok := tw.source.parents[tw.source.branchSHA]; !ok {
			tw.source.parents[tw.source.branchSHA] = []string{tdBase}
		}
		tw.source.mu.Unlock()
	}
	return tw, receipt, landed
}

// tests/dispatch-tick-duties.test.ts > an integration commit whose answer and first read were lost > is read back by
// the scheduled passes of its %s project and recorded, sending nothing again
func TestTickDutiesCALostIntegrationIsReadBackAndRecorded(t *testing.T) {
	t.Parallel()
	for _, status := range []string{"active", "paused"} {
		t.Run(status, func(t *testing.T) {
			tw, receipt, landed := tdCLostIntegration(t, fmt.Sprintf("is read back by the scheduled passes of its %s project and recorded, sending nothing again", status))
			// The pause of the paused case was made before the seeded pass.
			if got := textAt(tw.record("projects", tw.project), "status"); got != status {
				t.Fatalf("project %s, want %s", got, status)
			}
			sends, _, _, _, _, _ := tw.source.counts()
			tw.scheduled().run(5)
			tdMatch(t, "the receipt", tw.record("operations", textAt(receipt, "id")), `{"state":"confirmed"}`)
			if got := textAt(tw.pullRecord(), "publishedHeadSha"); got != landed {
				t.Fatalf("published head %s, want the landed %s", got, landed)
			}
			if publish, _, _, _, _, _ := tw.source.counts(); publish != sends || tw.source.count(0, "publish", nil) != 0 {
				t.Fatal("sent again")
			}
			if status == "paused" {
				tdMatch(t, "the project", tw.record("projects", tw.project), `{"status":"paused"}`)
			}
		})
	}
}

// tests/dispatch-tick-duties.test.ts > an integration commit whose answer and first read were lost > keeps its
// receipt unclear, sending nothing, while each read fails
func TestTickDutiesCALostIntegrationStaysUnclearWhileEachReadFails(t *testing.T) {
	t.Parallel()
	tw, receipt, _ := tdCLostIntegration(t, "keeps its receipt unclear, sending nothing, while each read fails")
	tdMatch(t, "the project", tw.record("projects", tw.project), `{"status":"paused"}`)
	tw.source.wrap("pull", tdCFailing(domain.ProviderUnavailable))
	tw.source.wrap("findPull", tdCFailing(domain.ProviderUnavailable))
	settling := &tdCSettling{}
	tw.rewireLoop(func(loop *controlhandler.LoopServices) {
		settling.Delivery = loop.Delivery
		loop.Delivery = settling
	})
	tw.scheduled().run(3)
	settling.mu.Lock()
	settled := settling.calls
	settling.mu.Unlock()
	if settled < 3 {
		t.Fatalf("%d read-backs, want at least 3", settled)
	}
	tdMatch(t, "the receipt", tw.record("operations", textAt(receipt, "id")), `{"state":"unknown"}`)
	if tw.source.count(0, "publish", nil) != 0 {
		t.Fatal("sent again")
	}
}

// tdCUnconfirmed is the case's cancelled code work no conductor could follow, marked as having an unconfirmed end,
// over a runner that reads a run's executions again with observe; reads are the runs it was asked to read.
func tdCUnconfirmed(t *testing.T, name string, observation runtimeplatform.Observation) (*tdWorld, string, *[]string, *sync.Mutex) {
	var mu sync.Mutex
	reads := []string{}
	tw := tdNew(t, name, tdOptions{Runner: func(runner *tdRunner) runtimeplatform.Runner {
		return &tdObservingRunner{tdRunner: runner, observe: func(runID string) (runtimeplatform.Observation, error) {
			mu.Lock()
			defer mu.Unlock()
			reads = append(reads, runID)
			return observation, nil
		}}
	}})
	var unknown []string
	for _, run := range tw.runsOf() {
		if textAt(run, "status") == "unknown" {
			unknown = append(unknown, textAt(run, "id"))
		}
	}
	if len(unknown) != 1 {
		t.Fatalf("%d runs of an unconfirmed end, want one", len(unknown))
	}
	tdMatch(t, "the run", tw.record("runs", unknown[0]), `{"status":"unknown","stage":"termination_unknown"}`)
	return tw, unknown[0], &reads, &mu
}

// tests/dispatch-tick-duties.test.ts > work whose end could not be confirmed > is read again by scheduled passes when
// the installation’s only project is %s, and confirmed once its end shows
func TestTickDutiesCAnUnconfirmedEndIsReadAgainAndConfirmed(t *testing.T) {
	t.Parallel()
	for _, status := range []string{"active", "paused"} {
		t.Run(status, func(t *testing.T) {
			tw, run, reads, mu := tdCUnconfirmed(t, fmt.Sprintf("is read again by scheduled passes when the installation’s only project is %s, and confirmed once its end shows", status), runtimeplatform.Ended)
			if got := textAt(tw.record("projects", tw.project), "status"); got != status {
				t.Fatalf("project %s, want %s", got, status)
			}
			tw.scheduled().run(2)
			mu.Lock()
			read := slices.Contains(*reads, run)
			mu.Unlock()
			if !read {
				t.Fatal("the run's end was not read")
			}
			tdMatch(t, "the run", tw.record("runs", run), `{"status":"cancelled"}`)
			// Nothing new started for it.
			if started := tw.runner.startedSoFar(); len(started) != 0 {
				t.Fatalf("started %v", started)
			}
		})
	}
}

// tests/dispatch-tick-duties.test.ts > work whose end could not be confirmed > stays unconfirmed, starting nothing,
// while its end still cannot be read
func TestTickDutiesCAnUnconfirmedEndStaysUnconfirmedWhileUnreadable(t *testing.T) {
	t.Parallel()
	tw, run, reads, mu := tdCUnconfirmed(t, "stays unconfirmed, starting nothing, while its end still cannot be read", runtimeplatform.Unknown)
	tdMatch(t, "the project", tw.record("projects", tw.project), `{"status":"paused"}`)
	tw.scheduled().run(3)
	mu.Lock()
	n := 0
	for _, id := range *reads {
		if id == run {
			n++
		}
	}
	mu.Unlock()
	if n < 3 {
		t.Fatalf("read %d times, want at least 3", n)
	}
	tdMatch(t, "the run", tw.record("runs", run), `{"status":"unknown","stage":"termination_unknown"}`)
	if started := tw.runner.startedSoFar(); len(started) != 0 {
		t.Fatalf("started %v", started)
	}
}

// tdCQueued is the case's approved high-tier pull request in apply mode whose merge Milo queued with the provider,
// of a paused project, with the provider's merge queuing it as the case's replaced merge does.
func tdCQueued(t *testing.T, name string) *tdWorld {
	tw := tdNew(t, name, tdOptions{})
	tdMatch(t, "the project", tw.record("projects", tw.project), `{"status":"paused"}`)
	// The case's provider merge queues the pull request instead of merging it.
	tw.source.wrap("merge", func(args []any, _ func() (any, error)) (any, error) {
		pull := args[0].(*cstore.RemotePull)
		tw.source.edit(pull.RemoteID, func(current *cstore.RemotePull) { current.MergeQueued = true })
		return nil, nil
	})
	return tw
}

// tests/dispatch-tick-duties.test.ts > a pull request Milo put in the provider merge queue when its project is paused
// > is cancelled by the next scheduled pass when the cancellation at the pause failed, and nothing merges
func TestTickDutiesCAQueuedMergeIsCancelledByTheNextPass(t *testing.T) {
	t.Parallel()
	tw := tdCQueued(t, "is cancelled by the next scheduled pass when the cancellation at the pause failed, and nothing merges")
	tdMatch(t, "the pull request", tw.pullRecord(), `{"mergeState":"unknown"}`)
	if !tw.source.pull(tw.remote).MergeQueued {
		t.Fatal("the provider's queue is gone before the passes")
	}
	merges := tw.source.merges()
	passes := tw.scheduled()
	passes.run(2)
	if tw.source.pull(tw.remote).MergeQueued {
		t.Fatal("still queued")
	}
	if got := tw.tdCOperations("cancel_merge"); !slices.Equal(got, []string{"confirmed"}) {
		t.Fatalf("cancellations %v, want [confirmed]", got)
	}
	tdMatch(t, "the pull request", tw.pullRecord(), `{"mergeState":"blocked","remote":{"state":"open","mergeQueued":false}}`)
	if tw.source.merges() != merges || tw.source.count(0, "merge", nil) != 0 {
		t.Fatal("a merge")
	}
	// Once the provider shows the queue gone, later passes leave the pull request alone.
	mark := tw.source.mark()
	passes.run(2)
	if n := tw.source.count(mark, "pull", nil); n != 0 {
		t.Fatalf("%d reads", n)
	}
}

// tests/dispatch-tick-duties.test.ts > a pull request Milo put in the provider merge queue when its project is paused
// > is read back by the next scheduled pass when the answer to the cancellation at the pause was lost
func TestTickDutiesCAQueuedMergeWhoseCancellationAnswerWasLostIsReadBack(t *testing.T) {
	t.Parallel()
	tw := tdCQueued(t, "is read back by the next scheduled pass when the answer to the cancellation at the pause was lost")
	if got := tw.tdCOperations("cancel_merge"); !slices.Equal(got, []string{"unknown"}) {
		t.Fatalf("cancellations %v, want [unknown]", got)
	}
	tw.scheduled().run(2)
	if got := tw.tdCOperations("cancel_merge"); !slices.Equal(got, []string{"confirmed"}) {
		t.Fatalf("cancellations %v, want [confirmed]", got)
	}
	tdMatch(t, "the pull request", tw.pullRecord(), `{"mergeState":"blocked"}`)
}

// tests/dispatch-tick-duties.test.ts > a pull request Milo put in the provider merge queue when its project is paused
// > records the merge the provider made from its queue while the project is paused, as Milo’s
func TestTickDutiesCAMergeFromTheQueueOfAPausedProjectIsMilos(t *testing.T) {
	t.Parallel()
	tw := tdCQueued(t, "records the merge the provider made from its queue while the project is paused, as Milo’s")
	tw.source.wrap("cancelMerge", tdCFailing(domain.ProviderUnavailable))
	// The queue merged the pull request before any cancellation reached it (as the seeded provider shows it).
	if got := tw.source.pull(tw.remote); got.State != "merged" || got.MergeQueued {
		t.Fatalf("provider pull request %s queued %v, want merged", got.State, got.MergeQueued)
	}
	tw.scheduled().run(2)
	tdMatch(t, "the pull request", tw.pullRecord(), `{"remote":{"state":"merged"},"mergeState":"merged","mergedBy":{"by":"milo"}}`)
}

// tdCReconciling is a scheduled pass, then the steps of every run a conductor holds, as the state machine invokes
// them, then the runs service's queued work (reconciling).
func tdCReconciling(tw *tdWorld) func() {
	passes := tw.scheduled()
	return func() {
		tw.t.Helper()
		passes.run(1)
		ctx := context.Background()
		for range 20 {
			moved := false
			for _, run := range tw.list("runs") {
				conductor := textAt(run, "conductor", "id")
				status := textAt(run, "status")
				if conductor == "" || (status != "queued" && status != "running") {
					continue
				}
				answer, err := tw.services.Runs.Advance(ctx, textAt(run, "id"), conductor, 5_000)
				if err == nil && answer.Next == ports.Continue {
					moved = true
				}
			}
			if !moved {
				break
			}
		}
		tw.tick()
	}
}

const (
	tdCAbsent  = "활성 프로젝트 관리자가 없어"
	tdCNotOpen = "열린 PR이 아닙니다."
)

// tdCSetups are the two pull requests of a project left without an administrator: the GitHub pull request the
// contributor dana requested and delivered, which alice and bob review, and the medium CodeCommit pull request of
// dana's assigned request, which needs one approval of alice.
var tdCSetups = []struct {
	Provider  string
	Approvers []string
}{{"GitHub", []string{"user:alice", "user:bob"}}, {"CodeCommit", []string{"user:alice"}}}

// tdCCI sets the required CI test of the pull request's current head to status.
func tdCCI(tw *tdWorld, status string) {
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) {
		pull.UpToDate = cstore.Of(true)
		base := pull.BaseSHA
		pull.Checks = []cstore.CiCheck{{Name: "test", HeadSHA: pull.HeadSHA, BaseSHA: &base, Status: cstore.CiCheckStatus(status),
			Trusted: true, Enforced: true}}
	})
}

// tdCAbsentReasons is how many merge reasons of the record say no administrator is active.
func tdCAbsentReasons(record *jsjson.Object) int {
	n := 0
	for _, reason := range strings.Split(tdReasons(record), "\n") {
		if strings.Contains(reason, tdCAbsent) {
			n++
		}
	}
	return n
}

// tdCAdministrator is the project's enabled administrator, nil for none.
func (tw *tdWorld) tdCAdministrator() *cstore.User {
	tw.t.Helper()
	admin, err := tw.services.Ctx.Administrator(context.Background(), tw.project)
	if err != nil {
		tw.t.Fatal(err)
	}
	return admin
}

// tdCReinstate makes the operator the project's administrator again, as an operator writes it.
func (tw *tdWorld) tdCReinstate() {
	tw.t.Helper()
	for _, membership := range tw.list("memberships") {
		if textAt(membership, "projectId") == tw.project && textAt(membership, "userId") == tw.actor.ID {
			tw.edit("memberships", textAt(membership, "id"), func(record *jsjson.Object) { record.Set("role", "admin") })
			return
		}
	}
	tw.t.Fatal("no membership of the operator")
}

// tests/dispatch-tick-duties.test.ts > a pull request in apply mode of a project left without an enabled
// administrator > shows on %s that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is
// back
func TestTickDutiesCWithoutAnAdministratorNothingMergesUntilOneIsBack(t *testing.T) {
	t.Parallel()
	for _, setup := range tdCSetups {
		t.Run(setup.Provider, func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("shows on %s that Milo neither re-runs, repairs nor merges it, and merges it once an administrator is back", setup.Provider), tdOptions{})
			reconciled := tdCReconciling(tw)
			// The project's only administrator made themselves a contributor before the seeded pass.
			if tw.tdCAdministrator() != nil {
				t.Fatal("an administrator is left")
			}
			for range 8 {
				if tw.judged() {
					break
				}
				reconciled()
			}
			tdMatch(t, "the judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"judged"}`)
			for _, approver := range setup.Approvers {
				tw.source.approve(tw.remote, approver)
			}
			tdCCI(tw, "failed")
			for range 3 {
				reconciled()
			}
			failing := tw.pullRecord()
			if got := textAt(failing, "mergeState"); got != "blocked" {
				t.Fatalf("merge state %s, want blocked", got)
			}
			if n := tdCAbsentReasons(failing); n != 1 {
				t.Fatalf("%d absent reasons in %q, want 1", n, tdReasons(failing))
			}
			if _, _, _, _, _, reruns := tw.source.counts(); reruns != 0 {
				t.Fatalf("%d re-runs", reruns)
			}
			for _, run := range tw.runsOf() {
				if textAt(run, "kind") == "pull_repair" {
					t.Fatal("a repair run")
				}
			}
			// Every merge condition holds once the CI passes; Milo still has no administrator to merge as.
			tdCCI(tw, "passed")
			for range 2 {
				reconciled()
			}
			ready := tw.pullRecord()
			if got := textAt(ready, "mergeState"); got != "blocked" {
				t.Fatalf("merge state %s, want blocked", got)
			}
			if n := tdCAbsentReasons(ready); n != 1 {
				t.Fatalf("%d absent reasons in %q, want 1", n, tdReasons(ready))
			}
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
			// An operator makes them the project's administrator again: the next reconciliation drops the reason
			// and Milo merges once.
			tw.tdCReinstate()
			reconciled()
			if strings.Contains(tdReasons(tw.pullRecord()), tdCAbsent) {
				t.Fatal("the absent reason stays")
			}
			for n := 0; n < 8 && tw.source.merges() == 0; n++ {
				reconciled()
			}
			resumed := tw.pullRecord()
			if strings.Contains(tdReasons(resumed), tdCAbsent) {
				t.Fatal("the absent reason is back")
			}
			if got := textAt(resumed, "mergeState"); got != "merged" {
				t.Fatalf("merge state %s, want merged", got)
			}
			if tw.source.merges() != 1 {
				t.Fatalf("%d merges, want 1", tw.source.merges())
			}
		})
	}
}

// tdCMerges are the rows of the cases of a person's merge or closure: each provider with or without an enabled
// administrator.
var tdCMerges = []struct {
	Provider     string
	Administered bool
}{{"GitHub", false}, {"GitHub", true}, {"CodeCommit", false}, {"CodeCommit", true}}

// tests/dispatch-tick-duties.test.ts > a pull request in apply mode of a project left without an enabled
// administrator > shows on %s only the merge a person made on the provider before the tier approvals, with an enabled
// administrator: %s
func TestTickDutiesCAPersonsMergeBeforeTheApprovalsShowsOnlyTheMerge(t *testing.T) {
	t.Parallel()
	for _, row := range tdCMerges {
		t.Run(fmt.Sprintf("%s/%v", row.Provider, row.Administered), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("shows on %s only the merge a person made on the provider before the tier approvals, with an enabled administrator: %v", row.Provider, row.Administered), tdOptions{})
			reconciled := tdCReconciling(tw)
			if (tw.tdCAdministrator() != nil) != row.Administered {
				t.Fatal("the seeded administrator is not the case's")
			}
			// Its project's ticks review it (again after a membership change) and check whether Milo merges it.
			for range 3 {
				reconciled()
			}
			for range 8 {
				if tw.judged() {
					break
				}
				reconciled()
			}
			for range 2 {
				reconciled()
			}
			waiting := tw.pullRecord()
			requiredValue, _ := member(waiting, "tierJudgment", "requiredApprovals").(float64)
			required := int(requiredValue)
			if required <= 0 {
				t.Fatalf("required approvals %d", required)
			}
			if textAt(waiting, "mergeState") == "merged" {
				t.Fatal("merged")
			}
			if reasons, _ := member(waiting, "mergeReasons").([]any); len(reasons) == 0 {
				t.Fatal("no merge reason")
			}
			if (tdCAbsentReasons(waiting) > 0) != !row.Administered {
				t.Fatalf("reasons %q", tdReasons(waiting))
			}
			// One approval short of the tier's count, a person merges it on the provider.
			if required > 1 {
				tw.source.approve(tw.remote, "user:alice")
			}
			tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "merged" })
			for range 2 {
				reconciled()
			}
			merged := tw.pullRecord()
			tdMatch(t, "the pull request", merged, `{"mergeState":"merged","mergeReasons":[]}`)
			if got, want := asJSON(member(merged, "mergedBy")), fmt.Sprintf(`{"by":"person","required":%d,"approved":%d}`, required, required-1); got != want {
				t.Fatalf("merged by %s, want %s", got, want)
			}
			if tw.source.merges() != 0 {
				t.Fatal("Milo merged")
			}
			// Later passes keep it that way.
			for range 2 {
				reconciled()
			}
			tdMatch(t, "the pull request", tw.pullRecord(), `{"mergeReasons":[]}`)
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a pull request in apply mode of a project left without an enabled
// administrator > shows on %s only that a pull request a person closed is not open, also once an administrator is
// back, with an enabled administrator: %s
func TestTickDutiesCAClosedPullRequestShowsOnlyThatItIsNotOpen(t *testing.T) {
	t.Parallel()
	for _, row := range tdCMerges {
		t.Run(fmt.Sprintf("%s/%v", row.Provider, row.Administered), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("shows on %s only that a pull request a person closed is not open, also once an administrator is back, with an enabled administrator: %v", row.Provider, row.Administered), tdOptions{})
			reconciled := tdCReconciling(tw)
			if (tw.tdCAdministrator() != nil) != row.Administered {
				t.Fatal("the seeded administrator is not the case's")
			}
			for range 3 {
				reconciled()
			}
			for range 8 {
				if tw.judged() {
					break
				}
				reconciled()
			}
			if waiting := tw.pullRecord(); (tdCAbsentReasons(waiting) > 0) != !row.Administered {
				t.Fatalf("reasons %q", tdReasons(waiting))
			}
			// A person closes it on the provider without merging.
			tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "closed" })
			for range 2 {
				reconciled()
			}
			notOpen := fmt.Sprintf(`{"mergeState":"not_requested","mergeReasons":[%q]}`, tdCNotOpen)
			closed := tw.pullRecord()
			if got := textAt(closed, "remote", "state"); got != "closed" {
				t.Fatalf("remote state %s, want closed", got)
			}
			tdMatch(t, "the pull request", closed, notOpen)
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
			if !row.Administered {
				// An operator makes them the project's administrator again; the closed pull request stays as it was.
				tw.tdCReinstate()
				if tw.tdCAdministrator() == nil {
					t.Fatal("no administrator")
				}
			}
			for range 3 {
				reconciled()
			}
			tdMatch(t, "the pull request", tw.pullRecord(), notOpen)
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
		})
	}
}

// tdCClosedOnGithub is the GitHub pull request judged by its project's ticks, then closed by a person; its
// required approvals.
func tdCClosedOnGithub(t *testing.T, name string) (*tdWorld, func(), int) {
	tw := tdNew(t, name, tdOptions{})
	reconciled := tdCReconciling(tw)
	for range 8 {
		if tw.judged() {
			break
		}
		reconciled()
	}
	requiredValue, _ := member(tw.pullRecord(), "tierJudgment", "requiredApprovals").(float64)
	required := int(requiredValue)
	if required != 2 {
		t.Fatalf("required approvals %d, want 2", required)
	}
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "closed" })
	for range 2 {
		reconciled()
	}
	tdMatch(t, "the pull request", tw.pullRecord(), fmt.Sprintf(`{"remote":{"state":"closed"},"mergeState":"not_requested","mergeReasons":[%q]}`, tdCNotOpen))
	return tw, reconciled, required
}

// tests/dispatch-tick-duties.test.ts > a Milo pull request a person closed on the provider and reopened > reads it on
// GitHub at every tick of its project, writing nothing while it stays closed
func TestTickDutiesCAClosedGithubPullRequestIsReadWritingNothing(t *testing.T) {
	t.Parallel()
	tw, reconciled, _ := tdCClosedOnGithub(t, "reads it on GitHub at every tick of its project, writing nothing while it stays closed")
	mark := tw.source.mark()
	p, m, l, c, r, x := tw.source.counts()
	for range 3 {
		reconciled()
	}
	if n := tw.source.count(mark, "pull", tdReadOf(tw.remote)); n < 3 {
		t.Fatalf("%d reads, want at least 3", n)
	}
	if p2, m2, l2, c2, r2, x2 := tw.source.counts(); [6]int{p, m, l, c, r, x} != [6]int{p2, m2, l2, c2, r2, x2} {
		t.Fatalf("writes %v, want %v", [6]int{p2, m2, l2, c2, r2, x2}, [6]int{p, m, l, c, r, x})
	}
	tdMatch(t, "the pull request", tw.pullRecord(), fmt.Sprintf(`{"remote":{"state":"closed"},"mergeState":"not_requested","mergeReasons":[%q]}`, tdCNotOpen))
}

// tests/dispatch-tick-duties.test.ts > a Milo pull request a person closed on the provider and reopened > returns to
// reconciliation on GitHub, showing it open again, and records the merge a person made of it. (A person's read's
// route answer, its 200 status and JSON, belongs to the routes; its refresh is re-enacted on the delivery service.)
func TestTickDutiesCAReopenedGithubPullRequestReturnsToReconciliation(t *testing.T) {
	t.Parallel()
	tw, reconciled, required := tdCClosedOnGithub(t, "returns to reconciliation on GitHub, showing it open again, and records the merge a person made of it")
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "open" })
	// A member's read from a management screen shows it open, without the reason it was not.
	refreshed, err := tw.services.Delivery.Refresh(context.Background(), tw.actor, tw.project, tw.pullID)
	if err != nil {
		t.Fatal(err)
	}
	tdMatch(t, "the refreshed pull request", refreshed.Object, `{"remote":{"state":"open"},"mergeState":"not_requested","mergeReasons":[]}`)
	reconciled()
	reopened := tw.pullRecord()
	if textAt(reopened, "remote", "state") != "open" || strings.Contains(tdReasons(reopened), tdCNotOpen) {
		t.Fatalf("reopened %s", asJSON(reopened))
	}
	// Its project's ticks review it again, as any open pull request.
	for range 8 {
		if tw.judged() {
			break
		}
		reconciled()
	}
	judged := tw.pullRecord()
	tdMatch(t, "the judgment", member(judged, "tierJudgment"), fmt.Sprintf(`{"status":"judged","requiredApprovals":%d}`, required))
	if strings.Contains(tdReasons(judged), tdCNotOpen) {
		t.Fatal("still not open")
	}
	// One approval short of the tier's count, a person merges it on the provider.
	tw.source.approve(tw.remote, "user:alice")
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "merged" })
	for range 2 {
		reconciled()
	}
	merged := tw.pullRecord()
	tdMatch(t, "the pull request", merged, `{"remote":{"state":"merged"},"mergeState":"merged","mergeReasons":[]}`)
	if got, want := asJSON(member(merged, "mergedBy")), fmt.Sprintf(`{"by":"person","required":%d,"approved":%d}`, required, required-1); got != want {
		t.Fatalf("merged by %s, want %s", got, want)
	}
	if tw.source.merges() != 0 {
		t.Fatal("Milo merged")
	}
}

// tests/dispatch-tick-duties.test.ts > a Milo pull request a person closed on the provider and reopened > records as a
// person merge on GitHub a pull request reopened and merged between two ticks of its project
func TestTickDutiesCAPullRequestReopenedAndMergedBetweenTicksIsAPersonMerge(t *testing.T) {
	t.Parallel()
	tw, reconciled, _ := tdCClosedOnGithub(t, "records as a person merge on GitHub a pull request reopened and merged between two ticks of its project")
	tw.source.edit(tw.remote, func(pull *cstore.RemotePull) { pull.State = "merged" })
	reconciled()
	merged := tw.pullRecord()
	tdMatch(t, "the pull request", merged, `{"remote":{"state":"merged"},"mergeState":"merged","mergeReasons":[]}`)
	// Closed, its judgment was gone, so the merge is of a head no tier judged.
	if got := asJSON(member(merged, "mergedBy")); got != `{"by":"person","required":null,"approved":null}` {
		t.Fatalf("merged by %s", got)
	}
	if tw.source.merges() != 0 {
		t.Fatal("Milo merged")
	}
}
