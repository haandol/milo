package cause

import (
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The causes, their targets, the pattern causes and threshold and the meaning causes are the TypeScript
// server's, in its order: testdata/causes.json is the recorded TypeScript behavior.
func TestCausesAreTheTypeScriptOnes(t *testing.T) {
	raw, err := os.ReadFile("testdata/causes.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	want := value.(*jsjson.Object)
	causes := func(values []cstore.Cause) []any {
		out := make([]any, len(values))
		for i, value := range values {
			out[i] = string(value)
		}
		return out
	}
	targets := jsjson.NewObject()
	for _, c := range FailureCauses {
		list := []any{}
		for _, target := range Targets[c] {
			list = append(list, string(target))
		}
		targets.Set(string(c), list)
	}
	got := jsjson.Obj("failureCauses", causes(FailureCauses), "causeTargets", targets, "patternCauses", causes(PatternCauses),
		"patternMinRequests", PatternMinRequests, "meaningCauses", causes(MeaningCauses))
	if g, w := string(jsjson.MustStringify(got)), string(jsjson.MustStringify(want)); g != w {
		t.Fatalf("got\n%s\nwant\n%s", g, w)
	}
	if len(Targets) != len(FailureCauses) {
		t.Fatalf("targets of %d causes, want %d", len(Targets), len(FailureCauses))
	}
}

// A cause allows exactly its targets; a cause outside the contract allows none.
func TestAllows(t *testing.T) {
	for _, c := range []struct {
		cause  cstore.Cause
		target ProposalTarget
		want   bool
	}{
		{cstore.KnowledgeGap, Baseline, true},
		{cstore.KnowledgeGap, Profile, false},
		{cstore.RequirementUnclear, Decision, true},
		{cstore.EvaluationInaccurate, Profile, false},
		{cstore.Incidental, Decision, false},
		{cstore.WorkflowInefficient, Profile, true},
		{cstore.Cause("unexplained"), Profile, false},
	} {
		if got := Allows(c.cause, c.target); got != c.want {
			t.Errorf("Allows(%s, %s) = %v, want %v", c.cause, c.target, got, c.want)
		}
	}
}
