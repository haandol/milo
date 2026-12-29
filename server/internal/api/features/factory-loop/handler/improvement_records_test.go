package factoryloophandler

import (
	"encoding/json"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ruleRecording is a recording of what the TypeScript factory loop rules answered, which the domain package keeps.
func ruleRecording(t *testing.T, name string) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("../domain/testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.Parse(string(raw))
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func TestWritesTheFixedAnalysisOfAnImprovementAsTypeScript(t *testing.T) {
	analysis := memberObject(ruleRecording(t, "typescript-loop.json"), "analysis")
	input := memberObject(analysis, "input")
	var points []cstore.ImprovementPoint
	for _, item := range recordedItems(input, "points") {
		var point cstore.ImprovementPoint
		if err := json.Unmarshal(jsjson.MustStringify(item), &point); err != nil {
			t.Fatal(err)
		}
		points = append(points, point)
	}
	baselineID, _ := input.String("baselineId")
	sourceSHA, _ := input.String("sourceSha")
	ontologyID, _ := input.Get("ontologyId")
	got := improvementAnalysis(points, recordedItems(input, "kept"), baselineID, sourceSHA, ontologyID)
	if got, want := string(jsjson.MustStringify(got)), string(jsjson.MustStringify(memberObject(analysis, "output"))); got != want {
		t.Fatalf("analysis\n%s\nTypeScript\n%s", got, want)
	}
}

func TestAnEndedBatchLetsGoOfTheClaim(t *testing.T) {
	recording := ruleRecording(t, "typescript-factory-loop.json")
	run := memberObject(memberObject(recording, "leavable"), "run")
	before := string(jsjson.MustStringify(run))
	ended := recordedItems(recording, "ended")
	for i, got := range []*jsjson.Object{endedBatch(run, "Closed by a person.", "actor-1", 500), endedBatch(run, "Milo ended it.", nil, 501)} {
		if got, want := string(jsjson.MustStringify(got)), string(jsjson.MustStringify(ended[i])); got != want {
			t.Errorf("ended batch\n%s\nTypeScript\n%s", got, want)
		}
	}
	if string(jsjson.MustStringify(run)) != before {
		t.Error("ending a batch changed the run it was given")
	}
}

func recordedItems(object *jsjson.Object, name string) []*jsjson.Object {
	value, _ := object.Get(name)
	var out []*jsjson.Object
	for _, item := range value.([]any) {
		out = append(out, item.(*jsjson.Object))
	}
	return out
}
