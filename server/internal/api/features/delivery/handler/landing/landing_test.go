package landing

import (
	"context"
	"encoding/json"
	"strings"
	"sync"
	"testing"

	deliveryrecords "github.com/haandol/milo/server/internal/api/features/delivery/records"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/forge"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// The cases the recorded calls cannot hold: a test that replaced the runs service's admission, a restart
// between recording a write and sending it, a failure before anything was sent, a head that moved while a pass
// judged it, and a later step that follows a round already counted. Each starts from the records of a recorded
// call and changes what the case needs.

// recordedCase is the first recorded call of call whose test name holds test.
func recordedCase(t *testing.T, test, call string) *jsjson.Object {
	t.Helper()
	for _, value := range list(fixture, "cases") {
		item := value.(*jsjson.Object)
		if strings.Contains(text(item, "test"), test) && text(item, "call") == call {
			return item
		}
	}
	t.Fatalf("no recorded %s call in %q", call, test)
	return nil
}

// again lets the world's provider answer each recorded source call n more times, for passes after the first.
func (w *world) again(n int) {
	recorded := w.source
	for range n {
		for _, entry := range recorded {
			w.source = append(w.source, &replayed{entry: entry.entry})
		}
	}
}

// refusingQueue refuses the next refusals admissions with code (every one when negative) and admits the rest
// through next, as a stopping controller or a used-up allowance refuses them: writing nothing.
type refusingQueue struct {
	next     PullTaskQueue
	refusals int
	code     domain.Code
	mu       sync.Mutex
	calls    int
}

func (q *refusingQueue) EnqueuePullTask(ctx context.Context, actor *cstore.User, projectID string, task runshandler.PullTask) (json.RawMessage, error) {
	q.mu.Lock()
	q.calls++
	refuse := q.refusals != 0
	if q.refusals > 0 {
		q.refusals--
	}
	q.mu.Unlock()
	if refuse {
		return nil, domain.NewError(q.code)
	}
	return q.next.EnqueuePullTask(ctx, actor, projectID, task)
}

// consider makes a pass over the recorded call's pull request as the store holds it now.
func (w *world) consider(item *jsjson.Object) error {
	t := w.t
	args := at(item, "args").(*jsjson.Object)
	project := decoded[cstore.Project](t, at(args, "project"))
	pull, err := deliveryrecords.Require[cstore.PullsClass](t.Context(), w.ctx, "pulls", text(args, "pull", "id"))
	if err != nil {
		t.Fatal(err)
	}
	return w.landing.Consider(t.Context(), w.actor(text(args, "actor")), &project, pull)
}

func (w *world) pull(id string) *Pull {
	pull, err := deliveryrecords.Require[cstore.PullsClass](w.t.Context(), w.ctx, "pulls", id)
	if err != nil {
		w.t.Fatal(err)
	}
	return pull
}

func (w *world) runsOf(kind cstore.RunKind) []*cstore.RunsClass {
	projectID := w.projectID()
	runs, err := deliveryrecords.ListValues[cstore.RunsClass](w.t.Context(), w.ctx, "runs", &projectID)
	if err != nil {
		w.t.Fatal(err)
	}
	var out []*cstore.RunsClass
	for _, run := range runs {
		if run.Kind == kind {
			out = append(out, run)
		}
	}
	return out
}

func (w *world) projectID() string {
	for id := range w.records()["projects"] {
		return id
	}
	return ""
}

// unchanged fails unless every record the call started from is as it was.
func unchanged(t *testing.T, w *world, item *jsjson.Object) {
	t.Helper()
	before := recordedSet(state(at(item, "before")))
	after := w.records()
	for _, kind := range kinds {
		if len(after[kind]) != len(before[kind]) {
			t.Errorf("%s: %d records, %d before", kind, len(after[kind]), len(before[kind]))
		}
		for id, body := range before[kind] {
			if after[kind][id] != body {
				t.Errorf("%s %s changed:\n%s\nbefore\n%s", kind, id, after[kind][id], body)
			}
		}
	}
}

// tests/ci-repair.test.ts: a CI repair whose admission was refused (a stopping controller or a control
// guard) writes nothing and is opened again on a later pass, and only one round opens for the head.
func TestRefusedRepairAdmissionIsOpenedAgainOnce(t *testing.T) {
	item := recordedCase(t, "traces a CI repair round in the repair run's trace", "consider")
	w := newWorld(t, item)
	w.again(1)
	queue := &refusingQueue{next: w.runs, refusals: 1, code: domain.NotReady}
	w.landing = NewLanding(w.ctx, w.delivery, queue, ticketshandler.Waits{Ctx: w.ctx})
	if err := w.consider(item); codeOf(err) != domain.NotReady {
		t.Fatalf("refused admission answered %v, want not_ready", err)
	}
	unchanged(t, w, item)
	for range 3 {
		if err := w.consider(item); err != nil {
			t.Fatal(err)
		}
	}
	pullID := text(item, "args", "pull", "id")
	head := text(item, "args", "pull", "remote", "headSha")
	rounds := w.runsOf(cstore.PullRepair)
	if len(rounds) != 1 || rounds[0].PullTask.HeadSHA != head || rounds[0].PullTask.PullID != pullID {
		t.Fatalf("repair rounds %v", asJSON(parsed(rounds)))
	}
	if got := w.pull(pullID).Value.CiRepairs; len(got) != 1 || got[0] != head {
		t.Errorf("ciRepairs %v, want [%s]", got, head)
	}
	if queue.calls != 2 {
		t.Errorf("%d admissions, want the refused one and one more", queue.calls)
	}
}

// tests/ci-repair.test.ts: an admission that finds the allowance used up meanwhile leaves the failure to people
// as exhausted and opens no round.
func TestUsedUpAllowanceAtAdmissionLeavesTheFailureToPeople(t *testing.T) {
	item := recordedCase(t, "traces a CI repair round in the repair run's trace", "consider")
	w := newWorld(t, item)
	w.landing = NewLanding(w.ctx, w.delivery, &refusingQueue{next: w.runs, refusals: -1, code: domain.BudgetExhausted}, ticketshandler.Waits{Ctx: w.ctx})
	if err := w.consider(item); err != nil {
		t.Fatal(err)
	}
	if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
		t.Errorf("%d repair rounds", len(rounds))
	}
	pull := w.pull(text(item, "args", "pull", "id"))
	repair, ok := pull.Value.CiRepair.Get()
	if !ok || repair.HeadSHA != pull.Value.Remote.HeadSHA || repair.State != cstore.Exhausted || repair.Reason != ciExhausted {
		t.Errorf("ciRepair %s", asJSON(deliveryrecords.Member(pull.Object, "ciRepair")))
	}
	if len(pull.Value.CiRepairs) != 0 {
		t.Errorf("ciRepairs %v", pull.Value.CiRepairs)
	}
}

// The tokens the request's work recorded count for its CI repairs too: at the request's token limit no repair round
// opens although its rounds and active time are left; while tokens are left one does.
func TestARequestAtItsTokenLimitOpensNoRepairRound(t *testing.T) {
	item := recordedCase(t, "traces a CI repair round in the repair run's trace", "consider")
	changeID := text(item, "args", "pull", "runId")
	for used, rounds := range map[float64]int{domain.DefaultTokenLimit: 0, 1_000: 1} {
		w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
			if kind == "runs" && text(record, "id") == changeID {
				record.Set("usage", jsjson.Obj("inputTokens", used-1, "outputTokens", 1.0, "totalTokens", used))
			}
		})
		if err := w.consider(item); err != nil {
			t.Fatal(err)
		}
		if opened := w.runsOf(cstore.PullRepair); len(opened) != rounds {
			t.Errorf("%d repair rounds after %v tokens, want %d", len(opened), used, rounds)
		}
	}
}

// The single CI re-run is recorded before it is sent: after a restart that lost everything past that write,
// the next pass sends no second re-run, and since the head still shows the replaced execution the unclear
// re-run counts as none and the head gets its repair round.
func TestRecordedRerunIsNeverSentAgainAfterARestart(t *testing.T) {
	item := recordedCase(t, "repairs required CI that still fails after its re-run, from the verified head", "consider")
	head := text(item, "args", "pull", "remote", "headSha")
	pullID := text(item, "args", "pull", "id")
	var failed []string
	w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
		if kind != "pulls" || text(record, "id") != pullID {
			return
		}
		var remote cstore.RemotePull
		if err := deliveryrecords.DecodeJSON(at(record, "remote"), &remote); err != nil {
			t.Fatal(err)
		}
		replaced := jsjson.NewObject()
		for _, check := range remote.Checks {
			if check.HeadSHA == head && check.Status == cstore.CiCheckStatusFailed {
				failed = append(failed, check.Name)
				replaced.Set(check.Name, nullText(executionOf(&remote, check.Name)))
			}
		}
		record.Set("ciReruns", []any{head}).Set("ciRerun", jsjson.Obj("headSha", head, "names", deliveryrecords.StringValues(failed), "replaced", replaced, "rerun", nil))
	})
	pull := w.pull(pullID)
	// No re-run is recorded for this pass; the provider is asked for the failure text of the repair.
	w.source = []*replayed{{entry: jsjson.Obj("operation", "ciFailures", "input", []any{parsed(&pull.Value.Remote), deliveryrecords.StringValues(failed)},
		"answer", []any{})}}
	if err := w.consider(item); err != nil {
		t.Fatal(err)
	}
	for _, missed := range w.missed {
		t.Errorf("an unexpected provider call: %s", missed)
	}
	after := w.pull(pullID)
	if got := asJSON(deliveryrecords.Member(after.Object, "ciRerun")); got != asJSON(deliveryrecords.Member(pull.Object, "ciRerun")) {
		t.Errorf("ciRerun %s, want it unchanged", got)
	}
	if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 1 || rounds[0].PullTask.HeadSHA != head {
		t.Errorf("repair rounds %s", asJSON(parsed(rounds)))
	}
}

// The credential is read before the re-run is recorded: a failed read records no re-run that was not sent and
// sends nothing.
func TestFailedCredentialReadRecordsNoRerun(t *testing.T) {
	item := recordedCase(t, "repairs required CI that still fails after its re-run, from the verified head", "consider")
	w := newWorld(t, item)
	w.source = nil
	w.db.RemoveSecrets()
	if err := w.consider(item); err == nil {
		t.Fatal("a pass without the credential succeeded")
	}
	for _, missed := range w.missed {
		t.Errorf("an unexpected provider call: %s", missed)
	}
	unchanged(t, w, item)
}

// A head that moved while a pass judged the earlier one is not the head judged: nothing is recorded for it.
func TestNothingIsRecordedForAHeadThatMovedMeanwhile(t *testing.T) {
	item := recordedCase(t, "leaves a binary conflict to people and reconsiders a round that did not finish", "consider")
	pullID := text(item, "args", "pull", "id")
	w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
		if kind == "pulls" && text(record, "id") == pullID {
			remote := at(record, "remote").(*jsjson.Object).Clone().Set("headSha", "a-person-pushed-meanwhile")
			record.Set("remote", remote)
		}
	})
	stored := w.records()["pulls"][pullID]
	args := at(item, "args").(*jsjson.Object)
	project := decoded[cstore.Project](t, at(args, "project"))
	if err := w.landing.Consider(t.Context(), w.actor(text(args, "actor")), &project, pullOf(t, at(args, "pull"))); err != nil {
		t.Fatal(err)
	}
	if got := w.records()["pulls"][pullID]; got != stored {
		t.Errorf("pull recorded for a head it was not judged on:\n%s\nbefore\n%s", got, stored)
	}
}

// A later step that follows a round its earlier step already counted counts nothing again: the run keeps its one
// round, is written once with the round's attempt, and the attempt has the number the round was counted as.
func TestAFollowedRoundIsNotCountedAgain(t *testing.T) {
	var item *jsjson.Object
	for _, value := range list(fixture, "cases") {
		candidate := value.(*jsjson.Object)
		if text(candidate, "call") == "execute" && text(candidate, "args", "run", "kind") == "pull_repair" && at(candidate, "failure") == nil {
			item = candidate
			break
		}
	}
	if item == nil {
		t.Fatal("no recorded CI repair round")
	}
	runID := text(item, "args", "run", "id")
	var revision float64
	w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
		if kind == "runs" && text(record, "id") == runID {
			record.Set("rounds", 1.0)
			revision, _ = record.Number("revision")
		}
	})
	run := decoded[cstore.RunsClass](t, at(item, "args", "run"))
	if _, err := w.tasks.Run(t.Context(), &run, &runtimeplatform.Lifecycle{}); err != nil {
		t.Fatal(err)
	}
	after, err := deliveryrecords.Require[cstore.RunsClass](t.Context(), w.ctx, "runs", runID)
	if err != nil {
		t.Fatal(err)
	}
	if after.Value.Rounds != 1 || after.Value.Revision != revision+1 {
		t.Errorf("rounds %v revision %v, want 1 and %v", after.Value.Rounds, after.Value.Revision, revision+1)
	}
	want, _ := jsjson.Parse(recordedSet(state(at(item, "after")))["runs"][runID])
	if got, expected := asJSON(deliveryrecords.Member(after.Object, "attempts")), asJSON(deliveryrecords.Member(want, "attempts")); got != expected {
		t.Errorf("attempts %s\nwant %s", got, expected)
	}
}

// Landing is off for a draft and for a bootstrap change, which people land: a pass reads nothing from the
// provider and writes nothing.
func TestLandingIsOffForADraftOrABootstrapChange(t *testing.T) {
	item := recordedCase(t, "integrates a moved target without overlap as a new Milo head", "consider")
	pullID := text(item, "args", "pull", "id")
	runID := text(item, "args", "pull", "runId")
	for name, edit := range map[string]func(kind string, record *jsjson.Object){
		"draft": func(kind string, record *jsjson.Object) {
			if kind == "pulls" && text(record, "id") == pullID {
				record.Set("remote", at(record, "remote").(*jsjson.Object).Clone().Set("draft", true))
			}
		},
		"bootstrap": func(kind string, record *jsjson.Object) {
			if kind == "runs" && text(record, "id") == runID {
				record.Set("profile", at(record, "profile").(*jsjson.Object).Clone().Set("checks", []any{}))
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			w := newEditedWorld(t, item, edit)
			w.source = nil
			before := w.records()
			if err := w.consider(item); err != nil {
				t.Fatal(err)
			}
			for _, missed := range w.missed {
				t.Errorf("an unexpected provider call: %s", missed)
			}
			if after := w.records(); asJSON(parsed(after)) != asJSON(parsed(before)) {
				t.Error("a pass wrote while landing was off")
			}
		})
	}
}

// While a conflict-resolution round of the pull request is queued or running, a later pass opens no other one
// and reads nothing from the provider.
func TestARunningConflictRoundOpensNoOther(t *testing.T) {
	item := recordedCase(t, "resolves overlapping changes in a counted round and integrates only a clean, checked result", "consider")
	w := newWorld(t, item)
	if err := w.consider(item); err != nil {
		t.Fatal(err)
	}
	if rounds := w.runsOf(cstore.PullLand); len(rounds) != 1 {
		t.Fatalf("%d conflict rounds after the first pass", len(rounds))
	}
	before := w.records()
	if err := w.consider(item); err != nil {
		t.Fatal(err)
	}
	for _, missed := range w.missed {
		t.Errorf("an unexpected provider call: %s", missed)
	}
	if after := w.records(); asJSON(parsed(after)) != asJSON(parsed(before)) {
		t.Error("the second pass wrote")
	}
}

// A head Milo does not record may be its own CI repair commit whose answer was lost: while that commit's outcome
// is read back, the failing CI is shown as waiting for it, and no repair round opens for the head.
func TestAnUnclearMiloCommitIsNotTakenForAPersonsHead(t *testing.T) {
	item := recordedCase(t, "traces a CI repair round in the repair run's trace", "consider")
	pullID := text(item, "args", "pull", "id")
	w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
		if kind == "pulls" && text(record, "id") == pullID {
			record.Set("publishedHeadSha", "an-earlier-milo-head")
		}
	})
	w.source = nil
	project := text(item, "args", "project", "id")
	receipt := jsjson.Obj("id", "unclear-repair", "projectId", project, "revision", 1.0, "createdAt", 1.0, "updatedAt", 1.0,
		"key", "repair:"+pullID+":an-earlier-milo-head:base", "kind", "ci_repair", "actorId", "admin", "targetId", pullID,
		"state", "unknown", "fingerprint", "f", "result", nil, "transmissionStarted", true)
	if err := cstore.Validate("operations", jsjson.MustStringify(receipt)); err != nil {
		t.Fatalf("the receipt is outside the contract: %v", err)
	}
	w.db.Seed(storetest.State{Documents: []storetest.Document{{Kind: "operations", ID: "unclear-repair", ProjectID: project, Revision: 1,
		Body: asJSON(receipt)}}})
	pull := pullOf(t, at(item, "args", "pull"))
	pull.Object.Set("publishedHeadSha", "an-earlier-milo-head")
	pull.Value.PublishedHeadSHA = new(string)
	*pull.Value.PublishedHeadSHA = "an-earlier-milo-head"
	args := at(item, "args").(*jsjson.Object)
	projectValue := decoded[cstore.Project](t, at(args, "project"))
	if err := w.landing.Consider(t.Context(), w.actor(text(args, "actor")), &projectValue, pull); err != nil {
		t.Fatal(err)
	}
	for _, missed := range w.missed {
		t.Errorf("an unexpected provider call: %s", missed)
	}
	repair, ok := w.pull(pullID).Value.CiRepair.Get()
	if !ok || repair.State != cstore.PullStateOutcomeUnknown || repair.Reason != commitUnclear+" 실패한 필수 CI의 수정을 기다립니다." {
		t.Errorf("ciRepair %s", asJSON(parsed(repair)))
	}
	if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
		t.Errorf("%d repair rounds", len(rounds))
	}
}

// A required GitHub check that ended skipped or neutral on the head satisfies it, as GitHub branch protection
// judges it: the landing pass sends no re-run, records no flaky CI and opens no CI repair round for it. A check
// that ended in any other conclusion still fails, so the head gets its single re-run. Each case starts from the
// recorded pass that re-runs the head's failed required check "test", with the provider showing "test" ended in
// the conclusion.
func TestASkippedOrNeutralRequiredCheckIsNeverRerunOrRepaired(t *testing.T) {
	item := recordedCase(t, "repairs required CI that still fails after its re-run, from the verified head", "consider")
	head := text(item, "args", "pull", "remote", "headSha")
	pullID := text(item, "args", "pull", "id")
	for _, conclusion := range []string{"skipped", "neutral", "cancelled", "timed_out"} {
		t.Run(conclusion, func(t *testing.T) {
			status := forge.CheckRunStatus("completed", conclusion)
			found := false
			w := newEditedWorld(t, item, func(kind string, record *jsjson.Object) {
				if kind != "pulls" || text(record, "id") != pullID {
					return
				}
				checks, _ := at(record, "remote", "checks").([]any)
				edited := make([]any, len(checks))
				for i, check := range checks {
					object := check.(*jsjson.Object).Clone()
					if text(object, "name") == "test" && text(object, "headSha") == head {
						object.Set("status", string(status))
						found = true
					}
					edited[i] = object
				}
				record.Set("remote", at(record, "remote").(*jsjson.Object).Clone().Set("checks", edited))
			})
			if !found {
				t.Fatal("the recorded pull request shows no check test on its head")
			}
			passed := status == cstore.CiCheckStatusPassed
			if passed {
				// A passing head needs nothing from the provider.
				w.source = nil
			}
			if err := w.consider(item); err != nil {
				t.Fatal(err)
			}
			for _, missed := range w.missed {
				t.Errorf("an unexpected provider call: %s", missed)
			}
			after := w.pull(pullID)
			reran := len(after.Value.CiReruns) == 1 && after.Value.CiReruns[0] == head
			if passed {
				if len(after.Value.CiReruns) != 0 || !deliveryrecords.Nullish(deliveryrecords.Member(after.Object, "ciRerun")) {
					t.Errorf("ciReruns %v ciRerun %s for a %s check", after.Value.CiReruns,
						asJSON(deliveryrecords.Member(after.Object, "ciRerun")), conclusion)
				}
				if !deliveryrecords.Nullish(deliveryrecords.Member(after.Object, "ciFlaky")) {
					t.Errorf("ciFlaky %s for a %s check", asJSON(deliveryrecords.Member(after.Object, "ciFlaky")), conclusion)
				}
				if _, marked := after.Value.CiRepair.Get(); marked {
					t.Errorf("ciRepair %s for a %s check", asJSON(deliveryrecords.Member(after.Object, "ciRepair")), conclusion)
				}
			} else if !reran {
				t.Errorf("ciReruns %v, want the head's single re-run of a %s check", after.Value.CiReruns, conclusion)
			}
			if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
				t.Errorf("%d repair rounds on the first pass over a %s check", len(rounds), conclusion)
			}
		})
	}
}
