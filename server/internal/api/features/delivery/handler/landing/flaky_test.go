package landing

import (
	"testing"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Flaky required CI (docs/adr/automation/merge): a required check whose failure Milo re-ran on a head and that
// a later read of the same head shows passed is recorded flaky on that head; no CI repair round opens for it
// there. A new head starts without records. Each case starts from the recorded pass that sends the head's single
// re-run of its failed check "test" (execution run-1) and reads the pull request back as the provider shows it.

// rerunCase is the recorded pass that sends the single re-run of the failed check "test".
func rerunCase(t *testing.T) *jsjson.Object {
	return recordedCase(t, "repairs required CI that still fails after its re-run, from the verified head", "consider")
}

// flakyWorld is a world over the re-run case whose delivery counts what each read adds as flaky.
type flakyWorld struct {
	*world
	item    *jsjson.Object
	pullID  string
	head    string
	counted []int
}

func newFlakyWorld(t *testing.T, edit func(kind string, record *jsjson.Object)) *flakyWorld {
	item := rerunCase(t)
	w := &flakyWorld{world: newEditedWorld(t, item, edit), item: item, pullID: text(item, "args", "pull", "id"),
		head: text(item, "args", "pull", "remote", "headSha")}
	w.delivery.OnFlaky = func(pull *Pull, added int) {
		if pull.Value.ID != w.pullID {
			t.Errorf("counted pull %s", pull.Value.ID)
		}
		w.counted = append(w.counted, added)
	}
	return w
}

// read records the provider showing the head's check "test" as status in execution.
func (w *flakyWorld) read(status cstore.CiCheckStatus, execution string) *Pull {
	t := w.t
	remote := w.pull(w.pullID).Value.Remote
	remote.Checks = []cstore.CiCheck{{Name: "test", HeadSHA: w.head, Status: status, Trusted: true, Enforced: true,
		Execution: cstore.Of(execution)}}
	w.source = append(w.source, &replayed{entry: jsjson.Obj("operation", "pull", "input", []any{remote.RemoteID}, "answer", parsed(&remote))})
	pull, err := w.delivery.Refresh(t.Context(), w.actor("admin"), w.projectID(), w.pullID)
	if err != nil {
		t.Fatal(err)
	}
	return pull
}

// pass is one landing pass over the pull request as the store holds it, failing on any provider call left
// unanswered.
func (w *flakyWorld) pass() {
	t := w.t
	if err := w.consider(w.item); err != nil {
		t.Fatal(err)
	}
	for _, missed := range w.missed {
		t.Errorf("an unexpected provider call: %s", missed)
	}
	w.missed = nil
}

// expectFailures lets the provider answer the repair's failure-text request for names, without text.
func (w *flakyWorld) expectFailures(names ...string) {
	remote := w.pull(w.pullID).Value.Remote
	w.source = append(w.source, &replayed{entry: jsjson.Obj("operation", "ciFailures", "input",
		[]any{parsed(&remote), deliveryrecords.StringValues(names)}, "answer", []any{})})
}

// flaky is the pull request's flaky CI records as stored, "none" without any.
func (w *flakyWorld) flaky() string {
	value := deliveryrecords.Member(w.pull(w.pullID).Object, "ciFlaky")
	if deliveryrecords.Nullish(value) {
		return "none"
	}
	return asJSON(value)
}

func flakyRecord(name, head string, at int64) string {
	return asJSON(jsjson.Obj("name", name, "headSha", head, "first", "failed", "rerun", "passed", "at", float64(at)))
}

// A failure that passes on the re-run of the same head is recorded flaky once, with the check, the head, both
// results and when; it opens no repair round, also once it fails again there, when it is left to people until it
// passes on the head again.
func TestAFailureThatPassesOnItsRerunIsFlakyAndGetsNoRepairRound(t *testing.T) {
	w := newFlakyWorld(t, nil)
	w.pass()
	if got := w.pull(w.pullID).Value.CiReruns; len(got) != 1 || got[0] != w.head {
		t.Fatalf("ciReruns %v, want the head's single re-run", got)
	}
	if got := w.flaky(); got != "none" {
		t.Fatalf("ciFlaky %s before any result of the re-run", got)
	}

	// The re-run passes in a new execution.
	at := w.clock()
	w.read(cstore.CiCheckStatusPassed, "run-2")
	if got, want := w.flaky(), "["+flakyRecord("test", w.head, at)+"]"; got != want {
		t.Fatalf("ciFlaky %s\nwant %s", got, want)
	}
	if len(w.counted) != 1 || w.counted[0] != 1 {
		t.Errorf("counted %v, want one record once", w.counted)
	}
	w.pass()
	if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
		t.Errorf("%d repair rounds for a passing flaky check", len(rounds))
	}

	// Reading the same result again records and counts nothing again.
	before := w.records()["pulls"][w.pullID]
	w.read(cstore.CiCheckStatusPassed, "run-2")
	if after := w.records()["pulls"][w.pullID]; after != before {
		t.Errorf("a second read of the same result wrote:\n%s\nbefore\n%s", after, before)
	}
	if len(w.counted) != 1 {
		t.Errorf("counted %v after the same read", w.counted)
	}

	// A person re-runs it and it fails on the same head: still flaky there, so no repair round; people decide.
	w.read(cstore.CiCheckStatusFailed, "run-3")
	w.pass()
	w.pass()
	if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
		t.Errorf("%d repair rounds for a flaky check failing again", len(rounds))
	}
	if got := w.flaky(); got != "["+flakyRecord("test", w.head, at)+"]" {
		t.Errorf("ciFlaky %s after the check failed again", got)
	}
	repair, ok := w.pull(w.pullID).Value.CiRepair.Get()
	if !ok || repair.HeadSHA != w.head || repair.State != cstore.Unresolved || repair.Reason != flakyLeft {
		t.Errorf("ciRepair %s, want the flaky failure left to people", asJSON(parsed(repair)))
	}

	// It passes on the head again: the person check goes away.
	w.read(cstore.CiCheckStatusPassed, "run-4")
	w.pass()
	if _, ok := w.pull(w.pullID).Value.CiRepair.Get(); ok {
		t.Errorf("ciRepair %s once the flaky check passed again", asJSON(deliveryrecords.Member(w.pull(w.pullID).Object, "ciRepair")))
	}
	if len(w.counted) != 1 {
		t.Errorf("counted %v, want the one record", w.counted)
	}
}

// A read that still shows the execution the re-run replaced is not the re-run's result, whatever it shows.
func TestTheReplacedExecutionIsNotTheRerunsResult(t *testing.T) {
	w := newFlakyWorld(t, nil)
	w.pass()
	w.read(cstore.CiCheckStatusPassed, "run-1")
	if got := w.flaky(); got != "none" {
		t.Errorf("ciFlaky %s from the replaced execution", got)
	}
}

// A failure that fails again on the re-run of the same head is not flaky: its repair round opens as before.
func TestAFailureThatFailsAgainOnItsRerunOpensTheRepairRound(t *testing.T) {
	w := newFlakyWorld(t, nil)
	w.pass()
	w.read(cstore.CiCheckStatusFailed, "run-2")
	w.expectFailures("test")
	w.pass()
	if got := w.flaky(); got != "none" {
		t.Errorf("ciFlaky %s for a consistent failure", got)
	}
	rounds := w.runsOf(cstore.PullRepair)
	if len(rounds) != 1 || rounds[0].PullTask.HeadSHA != w.head || len(rounds[0].PullTask.Failures) != 1 ||
		rounds[0].PullTask.Failures[0].Name != "test" {
		t.Errorf("repair rounds %s", asJSON(parsed(rounds)))
	}
	if len(w.counted) != 0 {
		t.Errorf("counted %v", w.counted)
	}
}

// earlierFlaky is the pull request with "test" recorded flaky on an earlier head, whose re-run record a later
// head would replace.
func earlierFlaky(pullID string) func(kind string, record *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		if kind != "pulls" || text(record, "id") != pullID {
			return
		}
		record.Set("ciReruns", []any{"an-earlier-head"}).
			Set("ciRerun", jsjson.Obj("headSha", "an-earlier-head", "names", []any{"test"}, "replaced", jsjson.Obj("test", "run-0"), "rerun", []any{"test"})).
			Set("ciFlaky", []any{jsjson.Obj("name", "test", "headSha", "an-earlier-head", "first", "failed", "rerun", "passed", "at", 1.0)})
	}
}

// A check flaky on an earlier head is not trusted on a new one: failing there, it gets the new head's single
// re-run first; passing on that re-run it is flaky on the new head too, failing again it gets its repair round.
func TestAFreshHeadIsReRunFirstAndJudgedOnItsOwn(t *testing.T) {
	pullID := text(rerunCase(t), "args", "pull", "id")
	earlier := flakyRecord("test", "an-earlier-head", 1)

	t.Run("passes on its re-run", func(t *testing.T) {
		w := newFlakyWorld(t, earlierFlaky(pullID))
		w.pass()
		if got := w.pull(w.pullID).Value.CiReruns; len(got) != 2 || got[1] != w.head {
			t.Fatalf("ciReruns %v, want the new head's re-run", got)
		}
		if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 0 {
			t.Fatalf("%d repair rounds before the new head's re-run", len(rounds))
		}
		at := w.clock()
		w.read(cstore.CiCheckStatusPassed, "run-2")
		if got, want := w.flaky(), "["+earlier+","+flakyRecord("test", w.head, at)+"]"; got != want {
			t.Errorf("ciFlaky %s\nwant %s", got, want)
		}
	})

	t.Run("fails again on its re-run", func(t *testing.T) {
		w := newFlakyWorld(t, earlierFlaky(pullID))
		w.pass()
		w.read(cstore.CiCheckStatusFailed, "run-2")
		w.expectFailures("test")
		w.pass()
		if got := w.flaky(); got != "["+earlier+"]" {
			t.Errorf("ciFlaky %s, want only the earlier head's", got)
		}
		if rounds := w.runsOf(cstore.PullRepair); len(rounds) != 1 || rounds[0].PullTask.HeadSHA != w.head {
			t.Errorf("repair rounds %s", asJSON(parsed(rounds)))
		}
	})
}

// A check flaky on the head is neither a reason for a repair round nor its input: another required check that
// still fails after the re-run gets the round alone.
func TestAFlakyCheckIsLeftOutOfAnotherChecksRepairRound(t *testing.T) {
	item := rerunCase(t)
	pullID := text(item, "args", "pull", "id")
	head := text(item, "args", "pull", "remote", "headSha")
	profileID := text(item, "args", "project", "profileId")
	w := newFlakyWorld(t, func(kind string, record *jsjson.Object) {
		switch {
		case kind == "profiles" && text(record, "id") == profileID:
			record.Set("requiredCi", []any{"test", "lint"})
		case kind == "pulls" && text(record, "id") == pullID:
			remote := at(record, "remote").(*jsjson.Object).Clone()
			remote.Set("checks", []any{
				jsjson.Obj("name", "test", "headSha", head, "baseSha", nil, "status", "failed", "trusted", true, "enforced", true, "execution", "run-3"),
				jsjson.Obj("name", "lint", "headSha", head, "baseSha", nil, "status", "failed", "trusted", true, "enforced", true, "execution", "lint-2"),
			})
			record.Set("remote", remote).Set("ciReruns", []any{head}).
				Set("ciRerun", jsjson.Obj("headSha", head, "names", []any{"test", "lint"}, "replaced", jsjson.Obj("test", "run-1", "lint", "lint-1"),
					"rerun", []any{"test", "lint"})).
				Set("ciFlaky", []any{jsjson.Obj("name", "test", "headSha", head, "first", "failed", "rerun", "passed", "at", 1.0)})
		}
	})
	w.source = nil
	w.expectFailures("lint")
	w.pass()
	rounds := w.runsOf(cstore.PullRepair)
	if len(rounds) != 1 || len(rounds[0].PullTask.Failures) != 1 || rounds[0].PullTask.Failures[0].Name != "lint" {
		t.Errorf("repair rounds %s, want one for lint alone", asJSON(parsed(rounds)))
	}
}

// The flaky rule reads only the pull request record: a check the head's re-run did not cover, or a re-run of
// another head, records nothing.
func TestOnlyTheHeadsRerunChecksCanBeFlaky(t *testing.T) {
	record := func(rerunHead string) *jsjson.Object {
		return jsjson.Obj("remote", jsjson.Obj("headSha", "head", "checks", []any{
			jsjson.Obj("name", "test", "headSha", "head", "status", "passed", "execution", "run-2"),
			jsjson.Obj("name", "lint", "headSha", "head", "status", "passed", "execution", "lint-2"),
		}), "ciRerun", jsjson.Obj("headSha", rerunHead, "names", []any{"test"}, "replaced", jsjson.Obj("test", "run-1"), "rerun", []any{"test"}))
	}
	next, added := deliveryhandler.ObservedFlaky(record("head"), 5)
	if added != 1 || asJSON(deliveryrecords.Member(next, "ciFlaky")) != "["+flakyRecord("test", "head", 5)+"]" {
		t.Errorf("added %d: %s", added, asJSON(next))
	}
	if next, added := deliveryhandler.ObservedFlaky(next, 6); added != 0 || asJSON(deliveryrecords.Member(next, "ciFlaky")) != "["+flakyRecord("test", "head", 5)+"]" {
		t.Errorf("a second read added %d: %s", added, asJSON(next))
	}
	if next, added := deliveryhandler.ObservedFlaky(record("another-head"), 5); added != 0 || deliveryrecords.Member(next, "ciFlaky") != (jsjson.Undefined{}) {
		t.Errorf("another head's re-run added %d: %s", added, asJSON(next))
	}
}
