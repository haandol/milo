package runshandler

import (
	"encoding/json"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

func reportedHook(t *testing.T, value any) *rt.HookResult {
	t.Helper()
	if value == nil {
		return nil
	}
	var hook rt.HookResult
	if err := json.Unmarshal(jsjson.MustStringify(value), &hook); err != nil {
		t.Fatal(err)
	}
	return &hook
}

// testdata/typescript-runs-handler.json `hooks`: what storedHook keeps of one reported hook — unknown hooks,
// statuses and negative durations left out, the output redacted and then cut to 4,000 UTF-16 code units (a
// surrogate pair the cut splits leaves its half), byte for byte.
func TestStoredHookIsTheTypeScriptRecord(t *testing.T) {
	for _, item := range at(recorded(t), "hooks").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			stored, err := StoredHook(t.Context(), fakeRedactor{}, "p-1", reportedHook(t, at(item, "hook")))
			if err != nil {
				t.Fatal(err)
			}
			if got, want := asJSON(HookRecord(stored)), asJSON(at(item, "stored")); got != want {
				t.Errorf("stored hook\n got %.300s\nwant %.300s", got, want)
			}
		})
	}
}

// testdata/typescript-runs-handler.json `rounds`: roundHooks reads at most ten reported hooks, keeps the known
// ones in order and answers none for a round that reported none or only unknown ones.
func TestRoundHooksAreTheTypeScriptRecords(t *testing.T) {
	for _, item := range at(recorded(t), "rounds").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			var reported []rt.HookResult
			for _, hook := range at(item, "hooks").([]any) {
				reported = append(reported, *reportedHook(t, hook))
			}
			stored, err := RoundHooks(t.Context(), fakeRedactor{}, "p-1", reported)
			if err != nil {
				t.Fatal(err)
			}
			var got any
			if stored != nil {
				got = HookRecords(stored)
			}
			if got, want := asJSON(got), asJSON(at(item, "stored")); got != want {
				t.Errorf("round hooks\n got %.300s\nwant %.300s", got, want)
			}
		})
	}
}

// A round whose time ended or that was cancelled keeps the hooks it owed as not run, under a status the previous
// release reads too.
func TestAnInterruptedRoundKeepsTheHooksItDidNotRun(t *testing.T) {
	t.Parallel()
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		args, _ := at(item, "args").(*jsjson.Object)
		candidate, _ := at(args, "candidate").(*jsjson.Object)
		result, _ := at(args, "result").(*jsjson.Object)
		if text(item, "call") != "accept" || at(item, "failure") != nil || outsideContract(item) != "" || candidate == nil || result == nil ||
			text(candidate, "kind") != "change" || len(items(member(result, "hooks"))) == 0 {
			continue
		}
		owed := jsjson.Obj("hook", "afterRun", "status", "timed_out", "durationMs", float64(0), "output", "", "notRun", true)
		item = item.Clone().Set("args", args.Clone().Set("result", result.Clone().Set("interrupted", true).Set("hooks", []any{owed})))
		r := newCandidateReplay(t, item, nil)
		if err := r.call(t, item); err != nil {
			t.Fatalf("%s: %v", text(item, "test"), err)
		}
		stored, _ := jsjson.Parse(r.records(t)["runs"][text(args, "id")])
		attempts := items(member(stored.(*jsjson.Object), "attempts"))
		if len(attempts) == 0 {
			t.Fatalf("%s: no attempt", text(item, "test"))
		}
		last := attempts[len(attempts)-1].(*jsjson.Object)
		if got, want := asJSON(member(last, "hooks")), asJSON([]any{owed}); got != want {
			t.Fatalf("%s: the round keeps %s, want %s", text(item, "test"), got, want)
		}
		return
	}
	t.Fatal("no recorded change round with hooks")
}
