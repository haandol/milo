package codexoutput

import (
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

func ptr[T any](value T) *T { return &value }

func lines(t *testing.T, events ...any) string {
	t.Helper()
	var out []string
	for _, event := range events {
		if text, ok := event.(string); ok {
			out = append(out, text)
			continue
		}
		raw, err := json.Marshal(event)
		if err != nil {
			t.Fatal(err)
		}
		out = append(out, string(raw))
	}
	return strings.Join(out, "\n")
}

func equal(t *testing.T, label string, got, want any) {
	t.Helper()
	if !reflect.DeepEqual(got, want) {
		gotJSON, _ := json.Marshal(got)
		wantJSON, _ := json.Marshal(want)
		t.Errorf("%s:\n got %s\nwant %s", label, gotJSON, wantJSON)
	}
}

// decoded is a notification's parameter as encoding/json decodes it.
func decoded(t *testing.T, text string) any {
	t.Helper()
	var value any
	if err := json.Unmarshal([]byte(text), &value); err != nil {
		t.Fatal(err)
	}
	return value
}

func TestParseKeepsStreamedReasoningOutAndRejectsMalformedFinalData(t *testing.T) {
	output := Parse(lines(t,
		map[string]any{"type": "item.completed", "item": map[string]any{"type": "reasoning", "text": "never-return-this"}},
		"malformed",
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": -1, "output_tokens": 2}},
	))
	equal(t, "output", output, Output{Text: "", Usage: nil})
}

func TestParseReadsTheFinalAnswerAndTheTurnUsage(t *testing.T) {
	answer := `{"kind":"change","summary":"Answer updated."}`
	output := Parse(lines(t,
		map[string]any{"type": "item.completed", "item": map[string]any{"type": "agent_message", "text": answer}},
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": 5, "output_tokens": 7}},
	))
	equal(t, "output", output, Output{Text: answer, Usage: &runtime.RuntimeWorkResultUsage{InputTokens: 5, OutputTokens: 7}})
}

func TestParseKeepsTheLastAnswerAndTheLastValidUsage(t *testing.T) {
	output := Parse(lines(t,
		map[string]any{"type": "item.completed", "item": map[string]any{"type": "agent_message", "text": "first"}},
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": 3, "output_tokens": 5}},
		"",
		"   ",
		`["item.completed"]`,
		`null`,
		`"text"`,
		map[string]any{"type": "item.completed", "item": map[string]any{"type": "agent_message", "text": "second"}},
		// A message without text, a usage that is not a count and a non-object usage change nothing.
		map[string]any{"type": "item.completed", "item": map[string]any{"type": "agent_message", "text": 3}},
		map[string]any{"type": "item.completed", "item": "agent_message"},
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": 1.5, "output_tokens": 2}},
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": 9007199254740992.0, "output_tokens": 2}},
		map[string]any{"type": "turn.completed", "usage": map[string]any{"input_tokens": "4", "output_tokens": 2}},
		map[string]any{"type": "turn.completed", "usage": "4"},
		map[string]any{"type": "turn.completed"},
		`{"type":"turn.completed","usage":{"input_tokens":1e400,"output_tokens":2}}`,
		map[string]any{"type": "item.started", "item": map[string]any{"type": "agent_message", "text": "partial"}},
	) + "\r\n")
	equal(t, "output", output, Output{Text: "second", Usage: &runtime.RuntimeWorkResultUsage{InputTokens: 3, OutputTokens: 5}})
	// The largest safe integer is a count; an exponent that names an integer is one too.
	safe := Parse(`{"type":"turn.completed","usage":{"input_tokens":9007199254740991,"output_tokens":1e3}}` + "\r")
	equal(t, "safe usage", safe.Usage, &runtime.RuntimeWorkResultUsage{InputTokens: 9007199254740991, OutputTokens: 1000})
	// A turn's cached input is kept as a part of its input, and only then.
	cached := Parse(`{"type":"turn.completed","usage":{"input_tokens":30,"cached_input_tokens":12,"output_tokens":4}}`)
	equal(t, "cached usage", cached.Usage, &runtime.RuntimeWorkResultUsage{InputTokens: 30, OutputTokens: 4, CachedInputTokens: ptr(int64(12))})
	excess := Parse(`{"type":"turn.completed","usage":{"input_tokens":3,"cached_input_tokens":12,"output_tokens":4}}`)
	equal(t, "excess cached usage", excess.Usage, &runtime.RuntimeWorkResultUsage{InputTokens: 3, OutputTokens: 4})
}

// tokenUsage is a thread report whose totals name a fifth of the input as cached input.
func tokenUsage(input, output int64) string {
	raw, _ := json.Marshal(map[string]any{
		"total": map[string]any{"inputTokens": input, "outputTokens": output, "totalTokens": input + output, "cachedInputTokens": input / 5, "reasoningOutputTokens": 0},
		"last":  map[string]any{"inputTokens": 1, "outputTokens": 1, "totalTokens": 2, "cachedInputTokens": 0, "reasoningOutputTokens": 0},
	})
	return string(raw)
}

// counted folds a thread's reports in order, as the session counts them.
func counted(t *testing.T, reports ...[2]int64) *ThreadTokenTotals {
	t.Helper()
	var totals *ThreadTokenTotals
	for _, report := range reports {
		reported := ThreadTotals(decoded(t, tokenUsage(report[0], report[1])))
		if reported == nil {
			t.Fatalf("the report %v was not read", report)
		}
		folded := FoldTokenTotals(totals, *reported)
		totals = &folded
	}
	return totals
}

func TestThreadTotalsCountTheAbsoluteTotalsNotTheLastResponse(t *testing.T) {
	equal(t, "totals", ThreadTotals(decoded(t, tokenUsage(10, 3))), &ThreadTokenTotals{InputTokens: 10, OutputTokens: 3, TotalTokens: 13, CachedInputTokens: ptr(int64(2))})
	// Two turns of one thread report their running totals; the last report holds the whole thread.
	equal(t, "two turns", counted(t, [2]int64{10, 3}, [2]int64{25, 7}), &ThreadTokenTotals{InputTokens: 25, OutputTokens: 7, TotalTokens: 32, CachedInputTokens: ptr(int64(5))})
}

// Cached input is a part of the input: a report without it, or of more cached input than input, or of one that
// is no count, names none; the fold keeps the largest seen and never more than the input.
func TestThreadTotalsKeepCachedInputWithinTheInput(t *testing.T) {
	for report, want := range map[string]*int64{
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12}}`:                         nil,
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12,"cachedInputTokens":11}}`:  nil,
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12,"cachedInputTokens":-1}}`:  nil,
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12,"cachedInputTokens":"4"}}`: nil,
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12,"cachedInputTokens":10}}`:  ptr(int64(10)),
		`{"total":{"inputTokens":10,"outputTokens":2,"totalTokens":12,"cachedInputTokens":0}}`:   ptr(int64(0)),
	} {
		totals := ThreadTotals(decoded(t, report))
		if totals == nil || totals.InputTokens != 10 {
			t.Fatalf("%s was not read", report)
		}
		equal(t, report, totals.CachedInputTokens, want)
	}
	cached := ThreadTokenTotals{InputTokens: 10, OutputTokens: 1, TotalTokens: 11, CachedInputTokens: ptr(int64(6))}
	without := ThreadTokenTotals{InputTokens: 12, OutputTokens: 1, TotalTokens: 13}
	equal(t, "kept after a report without it", FoldTokenTotals(&cached, without).CachedInputTokens, ptr(int64(6)))
	equal(t, "taken from a later report", FoldTokenTotals(&without, cached).CachedInputTokens, ptr(int64(6)))
}

func TestFoldCountsAbsoluteThreadTotalsOnceHoweverOftenOrLateTheyAreReported(t *testing.T) {
	equal(t, "totals", counted(t, [2]int64{10, 3}, [2]int64{10, 3}, [2]int64{40, 9}, [2]int64{40, 9}, [2]int64{25, 7}),
		&ThreadTokenTotals{InputTokens: 40, OutputTokens: 9, TotalTokens: 49, CachedInputTokens: ptr(int64(8))})
	// The fold copies the first report and never changes what it was given.
	report := ThreadTokenTotals{InputTokens: 1, OutputTokens: 2, TotalTokens: 3}
	first := FoldTokenTotals(nil, report)
	equal(t, "first", first, report)
	previous := ThreadTokenTotals{InputTokens: 5, OutputTokens: 1, TotalTokens: 6}
	equal(t, "per field", FoldTokenTotals(&previous, ThreadTokenTotals{InputTokens: 4, OutputTokens: 2, TotalTokens: 6}),
		ThreadTokenTotals{InputTokens: 5, OutputTokens: 2, TotalTokens: 6})
	equal(t, "unchanged", previous, ThreadTokenTotals{InputTokens: 5, OutputTokens: 1, TotalTokens: 6})
}

func TestThreadTotalsRefuseAMalformedReport(t *testing.T) {
	for _, report := range []string{
		`null`,
		`"total"`,
		`{}`,
		`{"total":null}`,
		`{"total":3}`,
		`{"total":{"inputTokens":1,"outputTokens":2}}`,
		`{"total":{"inputTokens":-1,"outputTokens":2,"totalTokens":1}}`,
		`{"total":{"inputTokens":1.5,"outputTokens":2,"totalTokens":3}}`,
		`{"total":{"inputTokens":"1","outputTokens":2,"totalTokens":3}}`,
		`{"last":{"inputTokens":1,"outputTokens":2,"totalTokens":3}}`,
	} {
		if totals := ThreadTotals(decoded(t, report)); totals != nil {
			t.Errorf("%s was read as %+v", report, *totals)
		}
	}
	if ThreadTotals(nil) != nil {
		t.Error("a missing report was read")
	}
}

func TestMergeRateLimitsRecordsTheLatestWindowsCodexReported(t *testing.T) {
	update := decoded(t, `{"limitId":"codex","primary":{"usedPercent":42,"windowDurationMins":300,"resetsAt":1800000000},"secondary":null}`)
	equal(t, "rate limits", MergeRateLimits(nil, update, 1234), &runtime.RuntimeWorkResultRateLimits{
		ObservedAt: 1234,
		Windows: []runtime.RuntimeWorkResultRateLimitsWindow{
			{Name: "codex.primary", UsedPercent: ptr(42.0), WindowMinutes: ptr(int64(300)), ResetsAt: ptr(int64(1_800_000_000_000))},
		},
	})
}

func TestMergeRateLimitsReplacesWindowsOfTheSameNameAndKeepsTheOthers(t *testing.T) {
	first := MergeRateLimits(nil, decoded(t, `{"limitName":"plus","limitId":"codex","primary":{"usedPercent":10},"secondary":{"usedPercent":20,"windowDurationMins":10080}}`), 1)
	equal(t, "names", first.Windows, []runtime.RuntimeWorkResultRateLimitsWindow{
		{Name: "plus.primary", UsedPercent: ptr(10.0)},
		{Name: "plus.secondary", UsedPercent: ptr(20.0), WindowMinutes: ptr(int64(10080))},
	})
	// A sparse update replaces only its own window, in the place it had.
	second := MergeRateLimits(first, decoded(t, `{"limitName":"plus","primary":{"usedPercent":150,"windowDurationMins":-1,"resetsAt":1.5}}`), 2)
	equal(t, "merged", second, &runtime.RuntimeWorkResultRateLimits{ObservedAt: 2, Windows: []runtime.RuntimeWorkResultRateLimitsWindow{
		{Name: "plus.primary", UsedPercent: ptr(100.0)},
		{Name: "plus.secondary", UsedPercent: ptr(20.0), WindowMinutes: ptr(int64(10080))},
	}})
	equal(t, "previous unchanged", first.Windows[0].UsedPercent, ptr(10.0))
	// Another limit adds its windows after the ones already recorded; a negative share is none used.
	third := MergeRateLimits(second, decoded(t, `{"limitName":"","limitId":"other","secondary":{"usedPercent":-5}}`), 3)
	equal(t, "added", third.Windows[2], runtime.RuntimeWorkResultRateLimitsWindow{Name: "other.secondary", UsedPercent: ptr(0.0)})
	// An update without any readable window keeps the recorded windows, observed again.
	equal(t, "observed again", MergeRateLimits(third, decoded(t, `{"primary":{"usedPercent":"10"}}`), 4), &runtime.RuntimeWorkResultRateLimits{ObservedAt: 4, Windows: third.Windows})
	equal(t, "array update", MergeRateLimits(third, decoded(t, `[]`), 5).ObservedAt, int64(5))
}

func TestMergeRateLimitsRecordsNoSnapshotWithoutAWindow(t *testing.T) {
	for _, update := range []string{`null`, `"limits"`, `7`, `{}`, `{"primary":null,"secondary":{"windowDurationMins":5}}`, `[]`} {
		if merged := MergeRateLimits(nil, decoded(t, update), 1); merged != nil {
			t.Errorf("%s was recorded as %+v", update, *merged)
		}
	}
	previous := &runtime.RuntimeWorkResultRateLimits{ObservedAt: 1, Windows: []runtime.RuntimeWorkResultRateLimitsWindow{{Name: "codex.primary", UsedPercent: ptr(1.0)}}}
	if merged := MergeRateLimits(previous, decoded(t, `"limits"`), 2); merged != previous {
		t.Error("an update that is not an object changed the snapshot")
	}
}

func TestMergeRateLimitsBoundsNamesAndWindows(t *testing.T) {
	label := strings.Repeat("l", 95)
	merged := MergeRateLimits(nil, decoded(t, `{"limitName":"`+label+`","primary":{"usedPercent":1,"resetsAt":9007199254741}}`), 1)
	equal(t, "name", merged.Windows[0].Name, strings.Repeat("l", 90)+".primary")
	// A reset time whose milliseconds are not a safe integer is unknown.
	equal(t, "unsafe reset", merged.Windows[0].ResetsAt, (*int64)(nil))
	safe := MergeRateLimits(nil, decoded(t, `{"primary":{"usedPercent":1,"resetsAt":9007199254}}`), 1)
	equal(t, "safe reset", safe.Windows[0].ResetsAt, ptr(int64(9007199254000)))
	// The label is bounded in UTF-16 code units.
	wide := MergeRateLimits(nil, decoded(t, `{"limitName":"`+strings.Repeat("😀", 50)+`","primary":{"usedPercent":1}}`), 1)
	equal(t, "wide name", wide.Windows[0].Name, strings.Repeat("😀", 45)+".primary")
	// Only the latest sixteen windows are kept.
	var snapshot *runtime.RuntimeWorkResultRateLimits
	for i := range 10 {
		snapshot = MergeRateLimits(snapshot, decoded(t, `{"limitId":"limit-`+string(rune('a'+i))+`","primary":{"usedPercent":1},"secondary":{"usedPercent":2}}`), int64(i))
	}
	if len(snapshot.Windows) != 16 {
		t.Fatalf("kept %d windows, want 16", len(snapshot.Windows))
	}
	equal(t, "oldest kept", snapshot.Windows[0].Name, "limit-c.primary")
	equal(t, "latest", snapshot.Windows[15].Name, "limit-j.secondary")
}
