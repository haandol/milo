// Package codexoutput reads what Codex reports: the final answer and usage of a one-shot invocation's JSON
// event stream, a thread's absolute token totals, and its account rate limits. It reads untrusted output the
// way a JavaScript runtime reads JSON, so a value counts only when it is a non-negative safe integer, and it
// ignores streamed reasoning and tool self-reports.
package codexoutput

import (
	"encoding/json"
	"math"
	"strconv"
	"strings"
	"unicode/utf16"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

// Output is what a one-shot invocation returned: the text of its last agent message, empty when there was
// none, and the usage of its last turn that reported a valid one, or nil.
type Output struct {
	Text  string
	Usage *runtime.RuntimeWorkResultUsage
}

// Parse reads a one-shot invocation's JSON event lines and keeps only the final structured answer and
// usage. A blank or malformed line, and any event other than a completed agent message with text or a
// completed turn whose usage holds two counts, is ignored. A turn's cached input count is kept when it is a count
// no larger than its input.
func Parse(output string) Output {
	var out Output
	for _, line := range strings.Split(output, "\n") {
		if strings.TrimSpace(line) == "" {
			continue
		}
		event, ok := decode(line)
		if !ok {
			continue
		}
		properties, _ := object(event)
		kind := properties["type"]
		if kind == "item.completed" {
			if item, ok := object(properties["item"]); ok && item["type"] == "agent_message" {
				if text, ok := item["text"].(string); ok {
					out.Text = text
				}
			}
		}
		if kind == "turn.completed" && truthy(properties["usage"]) {
			usage, _ := object(properties["usage"])
			input, inputOK := count(usage["input_tokens"])
			output, outputOK := count(usage["output_tokens"])
			if inputOK && outputOK {
				out.Usage = &runtime.RuntimeWorkResultUsage{InputTokens: input, OutputTokens: output}
				// The cached part of the input counts only as a part of it.
				if cached, ok := count(usage["cached_input_tokens"]); ok && cached <= input {
					out.Usage.CachedInputTokens = &cached
				}
			}
		}
	}
	return out
}

// decode parses one JSON value; numbers stay exact, so a number too large for a double is no error.
func decode(line string) (any, bool) {
	if !json.Valid([]byte(line)) {
		return nil, false
	}
	decoder := json.NewDecoder(strings.NewReader(line))
	decoder.UseNumber()
	var value any
	if err := decoder.Decode(&value); err != nil {
		return nil, false
	}
	return value, true
}

// object is the properties of a JSON value that JavaScript treats as an object: an object's own, and none
// for an array. Any other value is no object.
func object(value any) (map[string]any, bool) {
	switch v := value.(type) {
	case map[string]any:
		return v, true
	case []any:
		return map[string]any{}, true
	}
	return nil, false
}

// truthy is whether JavaScript treats a JSON value as true.
func truthy(value any) bool {
	switch v := value.(type) {
	case nil:
		return false
	case bool:
		return v
	case string:
		return v != ""
	case json.Number, float64:
		n, ok := number(v)
		return !ok || (n != 0 && !math.IsNaN(n))
	}
	return true
}

// number is a JSON number as a double, or false for a value that is no number or no finite double.
func number(value any) (float64, bool) {
	switch v := value.(type) {
	case float64:
		return v, !math.IsInf(v, 0) && !math.IsNaN(v)
	case json.Number:
		n, err := strconv.ParseFloat(string(v), 64)
		return n, err == nil
	}
	return 0, false
}

// maxSafeInteger is the largest integer a double represents exactly, and so every smaller one.
const maxSafeInteger = 1<<53 - 1

// safeInteger is whether a double is an integer no larger in magnitude than the largest safe integer.
func safeInteger(n float64) bool { return n == math.Trunc(n) && math.Abs(n) <= maxSafeInteger }

// count is a JSON value read as a count: a non-negative safe integer.
func count(value any) (int64, bool) {
	n, ok := number(value)
	if !ok || !safeInteger(n) || n < 0 {
		return 0, false
	}
	return int64(n), true
}

// ThreadTokenTotals are the absolute token totals of one Codex thread, as `thread/tokenUsage/updated`
// reports them.
type ThreadTokenTotals struct {
	InputTokens  int64
	OutputTokens int64
	TotalTokens  int64
	// CachedInputTokens is the part of InputTokens the thread reported as cached input; nil when it reported
	// none, or one that is no count or exceeds the input.
	CachedInputTokens *int64
}

// ThreadTotals reads the absolute totals of a `thread/tokenUsage/updated` notification's `tokenUsage`, a
// value as encoding/json decodes it, from its `total`; it is nil when the report is malformed. Per-response
// (`last`) values are ignored: only the thread totals are counted.
func ThreadTotals(tokenUsage any) *ThreadTokenTotals {
	usage, ok := object(tokenUsage)
	if !ok {
		return nil
	}
	total, ok := object(usage["total"])
	if !ok {
		return nil
	}
	input, inputOK := count(total["inputTokens"])
	output, outputOK := count(total["outputTokens"])
	sum, sumOK := count(total["totalTokens"])
	if !inputOK || !outputOK || !sumOK {
		return nil
	}
	totals := &ThreadTokenTotals{InputTokens: input, OutputTokens: output, TotalTokens: sum}
	if cached, ok := count(total["cachedInputTokens"]); ok && cached <= input {
		totals.CachedInputTokens = &cached
	}
	return totals
}

// FoldTokenTotals folds an absolute thread report into what was already counted, nil before the first
// report. Totals only grow, so the result is the largest report seen: a repeated or older report adds
// nothing, and the sum of the increments equals the last report.
func FoldTokenTotals(counted *ThreadTokenTotals, report ThreadTokenTotals) ThreadTokenTotals {
	if counted == nil {
		return report
	}
	folded := ThreadTokenTotals{
		InputTokens:  max(counted.InputTokens, report.InputTokens),
		OutputTokens: max(counted.OutputTokens, report.OutputTokens),
		TotalTokens:  max(counted.TotalTokens, report.TotalTokens),
	}
	// The cached input grows with the input and stays a part of it: the largest report seen, once any has one.
	for _, cached := range []*int64{counted.CachedInputTokens, report.CachedInputTokens} {
		if cached != nil && (folded.CachedInputTokens == nil || *cached > *folded.CachedInputTokens) {
			value := min(*cached, folded.InputTokens)
			folded.CachedInputTokens = &value
		}
	}
	return folded
}

// The bounds of a rate limit snapshot: a window name's length in UTF-16 code units, and the windows kept.
const (
	windowNameMax = 100
	windowsMax    = 16
)

// MergeRateLimits merges a sparse `account/rateLimits/updated` snapshot, a value as encoding/json decodes
// it, into the latest one, nil when none was recorded. An update that is not an object changes nothing.
// Each window is named after the update's limit name, else its limit ID, else "codex", bounded to 90 UTF-16
// code units, and the window key; the windows the update carries replace those of the same name in their
// place, and new ones follow. A used share is clamped to 0-100 and a window without a finite one is skipped;
// reset times arrive in seconds and are kept in milliseconds. The latest 16 windows are kept, and a snapshot
// without any window is not recorded. The previous snapshot is never modified.
func MergeRateLimits(previous *runtime.RuntimeWorkResultRateLimits, update any, observedAt int64) *runtime.RuntimeWorkResultRateLimits {
	if !truthy(update) {
		return previous
	}
	value, ok := object(update)
	if !ok {
		return previous
	}
	label := "codex"
	for _, key := range []string{"limitName", "limitId"} {
		if text, ok := value[key].(string); ok && text != "" {
			label = text
			break
		}
	}
	name := prefix(label, windowNameMax-10)
	var windows []runtime.RuntimeWorkResultRateLimitsWindow
	index := map[string]int{}
	set := func(window runtime.RuntimeWorkResultRateLimitsWindow) {
		if i, ok := index[window.Name]; ok {
			windows[i] = window
			return
		}
		index[window.Name] = len(windows)
		windows = append(windows, window)
	}
	if previous != nil {
		for _, window := range previous.Windows {
			set(window)
		}
	}
	for _, key := range []string{"primary", "secondary"} {
		if !truthy(value[key]) {
			continue
		}
		window, ok := object(value[key])
		if !ok {
			continue
		}
		used, ok := number(window["usedPercent"])
		if !ok {
			continue
		}
		recorded := runtime.RuntimeWorkResultRateLimitsWindow{Name: name + "." + key, UsedPercent: new(min(100, max(0, used)))}
		if minutes, ok := count(window["windowDurationMins"]); ok {
			recorded.WindowMinutes = &minutes
		}
		if seconds, ok := count(window["resetsAt"]); ok && safeInteger(float64(seconds)*1000) {
			recorded.ResetsAt = new(seconds * 1000)
		}
		set(recorded)
	}
	if len(windows) == 0 {
		return previous
	}
	return &runtime.RuntimeWorkResultRateLimits{ObservedAt: observedAt, Windows: windows[max(0, len(windows)-windowsMax):]}
}

// prefix is the first limit UTF-16 code units of text, as JavaScript's String.prototype.slice counts them;
// a surrogate pair the limit would split is left out whole, since a string holds no lone surrogate.
func prefix(text string, limit int) string {
	units := 0
	for i, r := range text {
		width := utf16.RuneLen(r)
		if width < 0 {
			width = 1
		}
		if units+width > limit {
			return text[:i]
		}
		units += width
	}
	return text
}
