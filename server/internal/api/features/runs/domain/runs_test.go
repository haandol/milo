package runsdomain

import (
	"encoding/json"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript run rules answered (the recorded TypeScript behavior,
// testdata/typescript-runs.json).
func recorded(t *testing.T, name string) any {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-runs.json")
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

func parsed(t *testing.T, text any) any {
	t.Helper()
	value, err := jsjson.Parse(text.(string))
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func decode(t *testing.T, value any, out any) {
	t.Helper()
	if err := json.Unmarshal(jsjson.MustStringify(value), out); err != nil {
		t.Fatal(err)
	}
}

func stringify(value any) string { return string(jsjson.MustStringify(value)) }

func TestAddedUsage(t *testing.T) {
	for _, item := range recorded(t, "usage").([]any) {
		var run cstore.RunsClass
		decode(t, field(item, "run"), &run)
		var reported *cstore.Usage
		decode(t, field(item, "reported"), &reported)
		got := AddedUsage(&run, reported)
		if want := recordJSON(t, field(item, "added")); mustJSON(t, got) != want {
			t.Errorf("AddedUsage(%s, %s) = %s, TypeScript %s", stringify(field(item, "run")),
				stringify(field(item, "reported")), mustJSON(t, got), want)
		}
	}
	for _, item := range recorded(t, "totals").([]any) {
		var usage cstore.Usage
		decode(t, field(item, "usage"), &usage)
		if got := TotalTokens(usage); got != field(item, "total") {
			t.Errorf("TotalTokens(%s) = %v", stringify(field(item, "usage")), got)
		}
	}
}

func TestLatestRateLimits(t *testing.T) {
	for _, item := range recorded(t, "rates").([]any) {
		run := cstore.RunsClass{RateLimits: cstore.Null[cstore.RateLimitSnapshot]()}
		if limits := field(item, "run"); limits != nil {
			var snapshot cstore.RateLimitSnapshot
			decode(t, limits, &snapshot)
			run.RateLimits = cstore.Of(snapshot)
		}
		var value *cstore.RateLimitSnapshot
		decode(t, field(item, "value"), &value)
		got := LatestRateLimits(&run, value)
		if want := recordJSON(t, field(item, "latest")); mustJSON(t, got) != want {
			t.Errorf("LatestRateLimits(%s) = %s, TypeScript %s", stringify(field(item, "value")), mustJSON(t, got), want)
		}
	}
}

func TestRoundProgress(t *testing.T) {
	for _, item := range recorded(t, "progress").([]any) {
		var checkpoint *cstore.RunCheckpoint
		decode(t, field(item, "checkpoint"), &checkpoint)
		var changes []cstore.FileChange
		decode(t, field(item, "changes"), &changes)
		got := RoundProgress(checkpoint, changes, field(item, "round").(float64), field(item, "advances").(bool))
		answer := map[string]any{"start": got.Start, "roundPaths": got.RoundPaths, "checkpoint": got.Checkpoint}
		want := field(item, "progress")
		for _, key := range []string{"start", "roundPaths", "checkpoint"} {
			if mustJSON(t, answer[key]) != recordJSON(t, field(want, key)) {
				t.Errorf("RoundProgress(%s, %s) %s = %s, TypeScript %s", stringify(field(item, "checkpoint")),
					stringify(field(item, "changes")), key, mustJSON(t, answer[key]), stringify(field(want, key)))
			}
		}
	}
}

func TestCandidateRules(t *testing.T) {
	if got := recorded(t, "repeatedFailureReason"); got != RepeatedFailureReason {
		t.Errorf("RepeatedFailureReason = %q, TypeScript %q", RepeatedFailureReason, got)
	}
	for _, item := range recorded(t, "harnessPaths").([]any) {
		path := field(item, "path").(string)
		if got := IsHarnessPath(path); got != field(item, "harness") {
			t.Errorf("IsHarnessPath(%q) = %v", path, got)
		}
	}
	for _, path := range []string{"docs/adr/a b", "docs/adr/a b"} {
		if IsHarnessPath(path) {
			t.Errorf("IsHarnessPath(%q) matches across a line terminator", path)
		}
	}
	for _, item := range recorded(t, "questions").([]any) {
		repository := field(item, "repository").(string)
		if got := OtherRepositoryQuestion(repository); got != field(item, "question") {
			t.Errorf("OtherRepositoryQuestion(%q) = %q", repository, got)
		}
	}
	for _, item := range recorded(t, "consumed").([]any) {
		var ids []string
		decode(t, field(item, "ids"), &ids)
		workID, _ := field(item, "workId").(string)
		got, changed := Consumed(ids, workID)
		want := field(item, "consumed").(*jsjson.Object)
		if !changed {
			if want.Len() != 0 {
				t.Errorf("Consumed(%v, %q) changes nothing, TypeScript %s", ids, workID, stringify(want))
			}
			continue
		}
		if wantIDs, _ := want.Get("phaseWorkIds"); mustJSON(t, got) != recordJSON(t, wantIDs) {
			t.Errorf("Consumed(%v, %q) = %v, TypeScript %s", ids, workID, got, stringify(wantIDs))
		}
	}
}

// mustJSON is the value's JSON with every object's keys sorted, so a Go record and the record TypeScript
// wrote compare by content: key order is not part of a record's meaning.
func mustJSON(t *testing.T, value any) string {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return sorted(t, raw)
}

func sorted(t *testing.T, raw []byte) string {
	t.Helper()
	var tree any
	if err := json.Unmarshal(raw, &tree); err != nil {
		t.Fatal(err)
	}
	out, err := json.Marshal(tree)
	if err != nil {
		t.Fatal(err)
	}
	return string(out)
}

// recordJSON is a recorded value's JSON with sorted keys (see mustJSON).
func recordJSON(t *testing.T, value any) string { return sorted(t, jsjson.MustStringify(value)) }

// Cached input is a part of the input: rounds add it once any reported it, a round's report of more cached than
// input counts none, and the run's cached input never exceeds its input.
func TestAddedUsageKeepsCachedInputWithinTheInput(t *testing.T) {
	t.Parallel()
	count := func(value float64) *float64 { return &value }
	model := "model"
	first := AddedUsage(&cstore.RunsClass{}, &cstore.Usage{InputTokens: 100, OutputTokens: 5, CachedInputTokens: count(40)})
	if first == nil || first.CachedInputTokens == nil || *first.CachedInputTokens != 40 {
		t.Fatalf("first round %+v", first)
	}
	run := &cstore.RunsClass{Model: &model, Usage: first}
	// A round without a cached report adds none of it.
	second := AddedUsage(run, &cstore.Usage{InputTokens: 50, OutputTokens: 5})
	if second.InputTokens != 150 || second.CachedInputTokens == nil || *second.CachedInputTokens != 40 {
		t.Fatalf("second round %+v", second)
	}
	// More cached than input, or a cached count that is no count, is not counted as cached.
	for _, cached := range []float64{51, -1, 1.5} {
		got := AddedUsage(&cstore.RunsClass{Model: &model, Usage: second}, &cstore.Usage{InputTokens: 50, OutputTokens: 1, CachedInputTokens: count(cached)})
		if got.InputTokens != 200 || *got.CachedInputTokens != 40 {
			t.Fatalf("cached %v: %+v", cached, got)
		}
	}
	// Without any cached report the run records none.
	if got := AddedUsage(&cstore.RunsClass{}, &cstore.Usage{InputTokens: 1, OutputTokens: 1}); got.CachedInputTokens != nil {
		t.Fatalf("no cached report %+v", got)
	}
}
