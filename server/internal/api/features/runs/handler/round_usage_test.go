package runshandler

import (
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

func usageRun(t *testing.T) *runRecord {
	t.Helper()
	model, tool := "model", "tool"
	total := 1_500.0
	value := &cstore.RunsClass{Model: &model, ToolVersion: &tool,
		Usage: &cstore.Usage{InputTokens: 1_000, OutputTokens: 500, TotalTokens: &total}}
	object := jsjson.Obj("usage", jsjson.Obj("inputTokens", 1_000.0, "outputTokens", 500.0, "totalTokens", 1_500.0))
	return &runRecord{value: value, object: object}
}

// A plan or evaluation stopped for a stall that reported no usage ended without a model result: the run keeps
// the usage it recorded instead of losing every earlier phase's tokens.
func TestAStalledPhaseWithoutUsageKeepsTheRunsRecordedUsage(t *testing.T) {
	t.Parallel()
	run := usageRun(t)
	got := roundUsage(run, jsjson.Obj("stalled", true, "usage", nil))
	if asJSON(got) != asJSON(member(run.object, "usage")) {
		t.Fatalf("usage %s, want %s", asJSON(got), asJSON(member(run.object, "usage")))
	}
}

// A stalled phase that did report usage adds it.
func TestAStalledPhaseWithUsageAddsIt(t *testing.T) {
	t.Parallel()
	run := usageRun(t)
	got := roundUsage(run, jsjson.Obj("stalled", true, "usage", jsjson.Obj("inputTokens", 10.0, "outputTokens", 5.0, "totalTokens", 15.0)))
	if total, _ := got.(*jsjson.Object).Number("totalTokens"); total != 1_515 {
		t.Fatalf("usage %s, want a total of 1515", asJSON(got))
	}
}

// A phase that produced a result without usage still leaves the run's usage unknown.
func TestAPhaseWithAResultAndNoUsageLeavesTheUsageUnknown(t *testing.T) {
	t.Parallel()
	if got := roundUsage(usageRun(t), jsjson.Obj("usage", nil)); got != nil {
		t.Fatalf("usage %s, want none", asJSON(got))
	}
}
