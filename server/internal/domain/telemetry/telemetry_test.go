package telemetry

import (
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The metric names are the TypeScript server's TELEMETRY_METRICS: testdata/metrics.json is the recorded
// TypeScript behavior.
func TestMetricsAreTheTypeScriptOnes(t *testing.T) {
	raw, err := os.ReadFile("testdata/metrics.json")
	if err != nil {
		t.Fatal(err)
	}
	want, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	got := jsjson.Obj("inFlight", MetricInFlight, "awaitingHuman", MetricAwaitingHuman, "merged", MetricMerged,
		"firstRound", MetricFirstRound, "finished", MetricFinished, "spans", MetricSpans)
	if g, w := string(jsjson.MustStringify(got)), string(jsjson.MustStringify(want)); g != w {
		t.Fatalf("got %s, want %s", g, w)
	}
}
