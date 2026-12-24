package factoryloopdomain

import (
	"encoding/json"
	"errors"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript factory-loop rules answered (the recorded TypeScript behavior,
// testdata/typescript-factory-loop.json).
func recorded(t *testing.T, name string) any {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-factory-loop.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	item, ok := value.(*jsjson.Object).Get(name)
	if !ok {
		t.Fatalf("no recorded %s", name)
	}
	return item
}

func field(item any, name string) any {
	value, _ := item.(*jsjson.Object).Get(name)
	return value
}

func list(value any) []any { return value.([]any) }

// decode reads a recorded value into a Go value through its JSON; a lone surrogate becomes U+FFFD, so values
// that hold one are read with jsjson instead.
func decode(t *testing.T, value any, out any) {
	t.Helper()
	if err := json.Unmarshal(jsjson.MustStringify(value), out); err != nil {
		t.Fatal(err)
	}
}

func stringify(value any) string { return string(jsjson.MustStringify(value)) }

// sorted is the JSON with every object's keys sorted: key order is not part of a record's meaning.
func sorted(t *testing.T, raw []byte) string {
	t.Helper()
	var tree any
	if err := json.Unmarshal(raw, &tree); err != nil {
		t.Fatal(err)
	}
	out, _ := json.Marshal(tree)
	return string(out)
}

func goJSON(t *testing.T, value any) string {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return sorted(t, raw)
}

func recordJSON(t *testing.T, value any) string { return sorted(t, jsjson.MustStringify(value)) }

func change(content any, encoding any) cstore.FileChange {
	value := cstore.FileChange{Path: domain.FactoryPath, Encoding: cstore.EChangeEncoding(encoding.(string))}
	if text, ok := content.(string); ok {
		value.Content = &text
	}
	return value
}

func TestDefinitionTheBatchWrote(t *testing.T) {
	for _, item := range list(recorded(t, "definitions")) {
		content, encoding := field(item, "content"), field(item, "encoding")
		docs := "x"
		run := cstore.RunsClass{
			Changes:     []cstore.FileChange{{Path: "docs/a.md", Content: &docs, Encoding: cstore.Utf8}, change(content, encoding)},
			Improvement: &cstore.RunImprovement{Commit: []cstore.FileChange{change(content, encoding), change("second", "utf8")}},
		}
		built := BuiltDefinition(&run)
		var got any
		if built != nil {
			got = *built
		}
		if got != field(item, "built") {
			t.Errorf("BuiltDefinition(%q, %s) = %q, TypeScript %q", content, encoding, got, field(item, "built"))
		}
		if want := stringify(field(item, "written")); stringify(WrittenDefinitions(&run)) != want {
			t.Errorf("WrittenDefinitions(%q, %s) = %v, TypeScript %s", content, encoding, WrittenDefinitions(&run), want)
		}
		if !ChangesDefinition(&run) {
			t.Error("a commit that writes MILO.md does not change the definition")
		}
	}
	none := recorded(t, "noDefinition")
	docs := "x"
	run := cstore.RunsClass{Changes: []cstore.FileChange{}, Improvement: &cstore.RunImprovement{
		Commit: []cstore.FileChange{{Path: "docs/a.md", Content: &docs, Encoding: cstore.Utf8}},
	}}
	if BuiltDefinition(&run) != nil || stringify(WrittenDefinitions(&run)) != stringify(field(none, "written")) ||
		ChangesDefinition(&run) != field(none, "changes") {
		t.Error("a batch that leaves MILO.md is read as writing it")
	}
	removed := cstore.RunsClass{Improvement: &cstore.RunImprovement{Commit: []cstore.FileChange{change(nil, "utf8")}}}
	if ChangesDefinition(&removed) != recorded(t, "changes") || len(WrittenDefinitions(&removed)) != 0 {
		t.Error("a removal of MILO.md is not a change without a written definition")
	}
}

func TestLeavableOut(t *testing.T) {
	leavable := recorded(t, "leavable")
	var run cstore.RunsClass
	decode(t, field(leavable, "run"), &run)
	if stringify(LeavableOut(&run)) != stringify(field(leavable, "out")) {
		t.Errorf("LeavableOut = %v", LeavableOut(&run))
	}
	if stringify(LeavableOut(&cstore.RunsClass{})) != stringify(field(leavable, "none")) {
		t.Error("a run without improvement leaves something out")
	}
}

func TestEndedBatchLetsGoOfTheClaim(t *testing.T) {
	var run cstore.RunsClass
	decode(t, field(recorded(t, "leavable"), "run"), &run)
	ended := list(recorded(t, "ended"))
	actor := "actor-1"
	for i, got := range []cstore.RunsClass{EndedBatch(run, "Closed by a person.", &actor, 500), EndedBatch(run, "Milo ended it.", nil, 501)} {
		if goJSON(t, got.Improvement) != recordJSON(t, field(ended[i], "improvement")) || got.UpdatedAt != field(ended[i], "updatedAt") {
			t.Errorf("EndedBatch = %s, TypeScript %s", goJSON(t, got.Improvement), recordJSON(t, field(ended[i], "improvement")))
		}
	}
	if run.Improvement.Comparing == nil || run.Improvement.Ended != nil || run.UpdatedAt != 1 {
		t.Error("EndedBatch changed the run it was given")
	}
}

func TestComparisonClaimed(t *testing.T) {
	for _, item := range list(recorded(t, "claims")) {
		var improvement *cstore.RunImprovement
		decode(t, field(item, "improvement"), &improvement)
		if got := ComparisonClaimed(improvement, field(item, "now").(float64)); got != field(item, "claimed") {
			t.Errorf("ComparisonClaimed(%s, %v) = %v", stringify(field(item, "improvement")), field(item, "now"), got)
		}
	}
}

func TestStateAndPullOfBatch(t *testing.T) {
	bundles := map[string]cstore.Evolution{}
	for _, item := range list(recorded(t, "bundles")) {
		var bundle cstore.Evolution
		decode(t, item, &bundle)
		bundles[bundle.ID] = bundle
	}
	for _, item := range list(recorded(t, "states")) {
		var run cstore.RunsClass
		decode(t, field(item, "run"), &run)
		var pulls []cstore.PullsClass
		decode(t, field(item, "pulls"), &pulls)
		if got := StateOfBatch(&run, pulls, bundles); string(got) != field(item, "state") {
			t.Errorf("StateOfBatch(%s, %s) = %s, TypeScript %s", stringify(field(item, "run")), stringify(field(item, "pulls")), got, field(item, "state"))
		}
		var got any
		if pull := BatchPull(&run, pulls); pull != nil {
			got = pull.ID
		}
		if got != field(item, "pull") {
			t.Errorf("BatchPull(%s, %s) = %v", stringify(field(item, "run")), stringify(field(item, "pulls")), got)
		}
	}
}

func TestBatchDefinitionHeldIsNotReady(t *testing.T) {
	var err error = BatchDefinitionHeld{}
	if domain.Safe(err).Code != domain.NotReady || err.Error() != BatchDefinitionHeldReason {
		t.Errorf("BatchDefinitionHeld = %v (%s)", domain.Safe(err).Code, err)
	}
}

func TestLacksMergesAsksUntilOneIsHeldOrUnknown(t *testing.T) {
	answers := map[string]*bool{"held": ptr(true), "free": ptr(false), "unknown": nil}
	for _, item := range list(recorded(t, "merges")) {
		var merges []*string
		decode(t, field(item, "merges"), &merges)
		asked := []string{}
		got, err := LacksMerges("commit-1", merges, func(version, commit string) (*bool, error) {
			asked = append(asked, version+":"+commit)
			return answers[commit], nil
		})
		if err != nil || got != field(item, "lacks") || stringify(asked) != stringify(field(item, "asked")) {
			t.Errorf("LacksMerges(%s) = %v after %v, TypeScript %v after %s", stringify(field(item, "merges")), got, asked,
				field(item, "lacks"), stringify(field(item, "asked")))
		}
	}
	failure := errors.New("provider failed")
	free := "free"
	if _, err := LacksMerges("c", []*string{&free}, func(string, string) (*bool, error) { return nil, failure }); !errors.Is(err, failure) {
		t.Error("a failed question does not fail the answer")
	}
}

// TestImprovementPoints replays the recorded points. Contract change (projects/evolution, 2026-12-09): each point
// also carries the enforcement its proposal plans, which the recorded points predate; the test checks that kind
// on its own and compares the rest as recorded.
func TestImprovementPoints(t *testing.T) {
	for _, item := range list(recorded(t, "reviews")) {
		var review cstore.Review
		decode(t, field(item, "review"), &review)
		points := ImprovementPoints(&review)
		for i, point := range points {
			if point.Enforcement == nil || *point.Enforcement != ProposedEnforcement(point.Proposal.RegisteredCheck) {
				t.Errorf("point %s enforcement %v, want what its proposal plans", point.ID, point.Enforcement)
			}
			points[i].Enforcement = nil
		}
		if got, want := goJSON(t, points), recordJSON(t, field(item, "points")); got != want {
			t.Errorf("ImprovementPoints(%s) = %s, TypeScript %s", stringify(field(item, "review")), got, want)
		}
	}
}

func TestParseRef(t *testing.T) {
	for _, item := range list(recorded(t, "refs")) {
		ref, ok := ParseRef(field(item, "value"))
		if ok != field(item, "valid") {
			t.Errorf("ParseRef(%s) = %v", stringify(field(item, "value")), ok)
		}
		if ok && (ref.Kind != field(field(item, "value"), "kind") || ref.ID != field(field(item, "value"), "id")) {
			t.Errorf("ParseRef(%s) = %+v", stringify(field(item, "value")), ref)
		}
	}
}

func TestRequestBasisHashesTheRecordAsStored(t *testing.T) {
	for _, item := range list(recorded(t, "requests")) {
		request, err := jsjson.Parse(field(item, "request").(string))
		if err != nil {
			t.Fatal(err)
		}
		if got := RequestBasis(request.(*jsjson.Object)); got != field(item, "basis") {
			t.Errorf("RequestBasis(%s) = %s, TypeScript %s", field(item, "request"), got, field(item, "basis"))
		}
	}
}

func TestExclusionReasonsLeaveTheExecutionMethodCounted(t *testing.T) {
	for _, cause := range []cstore.Cause{cstore.InstructionIgnored, cstore.EnvironmentGap, cstore.WorkflowInefficient} {
		if _, excluded := ExclusionReasons[cause]; excluded {
			t.Errorf("%s is excluded from patterns", cause)
		}
	}
	if len(ExclusionReasons) != 4 || len(AnalysisProse) != 18 {
		t.Error("the exclusion reasons or the prose properties differ from the TypeScript ones")
	}
}

func ptr[T any](value T) *T { return &value }
