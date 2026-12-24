package profilehandler

import (
	"context"
	"testing"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// verificationWorld is a project with the two draft revisions the TypeScript server kept.
func verificationWorld(t *testing.T) *world {
	t.Helper()
	scenario := at(recorded(t), "verification").(*jsjson.Object).Clone()
	state := at(scenario, "state").(*jsjson.Object).Clone()
	state.Delete("factoryDrafts")
	scenario.Set("state", state)
	w := newWorld(t, scenario)
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		for i, revision := range at(scenario, "revisions").([]any) {
			if _, err := w.store.Put(ctx, "factoryDrafts", jsjson.MustStringify(revision), int64(i)); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	return w
}

// planObject is a plan as the TypeScript rule answers it.
func planObject(plan *VerificationPlan) any {
	if plan == nil {
		return nil
	}
	if plan.Kind == Verify {
		return jsjson.Obj("kind", string(plan.Kind), "text", plan.Text, "input", plan.InputObject())
	}
	return jsjson.Obj("kind", string(plan.Kind), "source", string(plan.Source), "digest", plan.Digest, "problems", stringList(plan.Problems))
}

// tests/factory-definition-drafts.test.ts: what the runner is asked to verify ("gives a drafted project
// without MILO.md a baseline candidate ...", "verifies the checks of a MILO.md the commit already has ..."),
// with the plans of runs of another kind, of draft revisions no longer kept, of invalid or unreadable
// definitions and of the profile's hooks and tools.
func TestPlansEachBaselineRunsVerificationAsTypeScript(t *testing.T) {
	w := verificationWorld(t)
	for _, item := range at(recorded(t), "verification", "plans").([]any) {
		c := item.(*jsjson.Object)
		run := into[cstore.RunsClass](t, at(c, "run"))
		plan, err := FactoryVerificationPlan(t.Context(), w.ctx.Store, &run, into[rt.RuntimeSnapshot](t, at(c, "snapshot")))
		if err != nil {
			t.Fatal(err)
		}
		if got, want := asJSON(planObject(plan)), asJSON(at(c, "plan")); got != want {
			t.Errorf("%s:\n got  %s\n want %s", text(c, "name"), got, want)
		}
	}
}

func acceptedObject(accepted AcceptedVerification) *jsjson.Object {
	registered := make([]any, len(accepted.Registered))
	for i, check := range accepted.Registered {
		registered[i] = checkObject(check.Name, check.Command)
	}
	var verification, change any
	if accepted.Verification != nil {
		verification = accepted.Verification
	}
	if accepted.Change != nil {
		change = accepted.Change
	}
	return jsjson.Obj("verification", verification, "change", change, "registered", registered, "conflicts", stringList(accepted.Conflicts))
}

// tests/factory-definition-drafts.test.ts: the verification a baseline candidate records — the draft's
// definition candidate of the passed checks with each check's result and the redacted preparation, 검사 없음
// when every check is excluded, a commit's definition left as it is, and the conflicts that keep a candidate
// incomplete when the run returned no verification or one of another definition. (The run admission,
// dispatch and the baseline record itself move with the runs feature.)
func TestAcceptsEachVerificationAsTypeScript(t *testing.T) {
	w := verificationWorld(t)
	for _, item := range at(recorded(t), "verification", "accepted").([]any) {
		c := item.(*jsjson.Object)
		run := into[cstore.RunsClass](t, at(c, "run"))
		var output *rt.FactoryVerificationOutput
		if value, ok := at(c, "output").(*jsjson.Object); ok {
			answer := into[rt.FactoryVerificationOutput](t, value)
			output = &answer
		}
		var accepted AcceptedVerification
		err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
			var err error
			accepted, err = AcceptedFactoryVerification(ctx, w.ctx.Store, &run, into[rt.RuntimeSnapshot](t, at(c, "snapshot")), output, keepHook(w.store))
			return err
		})
		if err != nil {
			t.Fatal(err)
		}
		if got, want := asJSON(acceptedObject(accepted)), asJSON(at(c, "accepted")); got != want {
			t.Errorf("%s:\n got  %s\n want %s", text(c, "name"), got, want)
		}
	}
}

func TestSameCheckIsTheSameNameAndCommand(t *testing.T) {
	a := rt.Check{Name: "test", Command: []string{"node", "--test"}}
	if !SameCheck(a, rt.Check{Name: "test", Command: []string{"node", "--test"}}) ||
		SameCheck(a, rt.Check{Name: "test", Command: []string{"node", "--test", "x"}}) ||
		SameCheck(a, rt.Check{Name: "unit", Command: []string{"node", "--test"}}) {
		t.Fatal("check identity")
	}
}

// A check's declared time limit reaches the runner with its name and command; a check without one has no key.
func TestSendsTheRunnerEachChecksDeclaredTimeLimit(t *testing.T) {
	limit := int64(300_000)
	plan := &VerificationPlan{Kind: Verify, Input: rt.FactoryVerificationInput{Source: "commit", Digest: "d", Checks: []rt.Check{
		{Name: "e2e", Command: []string{"npm", "run", "e2e"}, TimeoutMS: &limit}, {Name: "unit", Command: []string{"npm", "test"}},
	}}}
	got := asJSON(plan.InputObject())
	want := `{"source":"commit","digest":"d","checks":[{"name":"e2e","command":["npm","run","e2e"],"timeoutMs":300000},{"name":"unit","command":["npm","test"]}]}`
	if got != want {
		t.Errorf("got  %s\nwant %s", got, want)
	}
}
