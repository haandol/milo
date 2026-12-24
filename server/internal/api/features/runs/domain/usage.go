package runsdomain

import (
	"math"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

const rateWindowsMax = 10

// count reports whether a reported value is a plain count: a non-negative safe integer.
func count(value float64) bool {
	return value >= 0 && value <= 1<<53-1 && value == math.Trunc(value)
}

func countOf(value *float64) bool { return value != nil && count(*value) }

// reported is the runner's reported use when it is a plain count; anything else is not recorded as usage.
func reported(usage *cstore.Usage) *cstore.Usage {
	if usage == nil || !count(usage.InputTokens) || !count(usage.OutputTokens) {
		return nil
	}
	next := &cstore.Usage{InputTokens: usage.InputTokens, OutputTokens: usage.OutputTokens}
	if countOf(usage.TotalTokens) {
		next.TotalTokens = ptr(*usage.TotalTokens)
	}
	if countOf(usage.Turns) {
		next.Turns = ptr(*usage.Turns)
	}
	// Cached input is a part of the input; a report of more cached input than input is not counted as cached.
	if countOf(usage.CachedInputTokens) && *usage.CachedInputTokens <= usage.InputTokens {
		next.CachedInputTokens = ptr(*usage.CachedInputTokens)
	}
	return next
}

// TotalTokens is a usage's total tokens (see budget.TotalTokens).
func TotalTokens(usage cstore.Usage) float64 { return budget.TotalTokens(usage) }

// AddedUsage is the run's usage after one more round that reported usage (nil when the round reported none).
// The first model result starts it: a run that names neither a model nor a tool version yet takes the round's
// usage when it is a plain count. Later rounds add to it, and a run that lost its earlier usage, or a round
// whose usage is not a plain count, leaves the run without one rather than looking cheaper than it was. Totals,
// turns and cached input are kept once any round reported them; a round that reported no cached input adds
// none, so the cached input never exceeds the input.
func AddedUsage(run *cstore.RunsClass, usage *cstore.Usage) *cstore.Usage {
	next := reported(usage)
	if run.Model == nil && run.ToolVersion == nil {
		return next
	}
	previous := run.Usage
	if previous == nil || next == nil {
		return nil
	}
	added := &cstore.Usage{
		InputTokens:  previous.InputTokens + next.InputTokens,
		OutputTokens: previous.OutputTokens + next.OutputTokens,
	}
	if previous.TotalTokens != nil || next.TotalTokens != nil {
		added.TotalTokens = ptr(TotalTokens(*previous) + TotalTokens(*next))
	}
	if previous.Turns != nil || next.Turns != nil {
		added.Turns = ptr(valueOr(previous.Turns) + valueOr(next.Turns))
	}
	if previous.CachedInputTokens != nil || next.CachedInputTokens != nil {
		added.CachedInputTokens = ptr(min(valueOr(previous.CachedInputTokens)+valueOr(next.CachedInputTokens), added.InputTokens))
	}
	return added
}

// LatestRateLimits is the newer of the run's and the round's rate-limit windows (nil: none). A round's
// windows count only when its observation time is a finite number and it has at most 10 windows, each named
// in at most 100 UTF-16 code units, whose numbers are finite or null; otherwise the run keeps its own. The
// run's are kept when they were observed later. Observability only, never a scheduling input.
func LatestRateLimits(run *cstore.RunsClass, value *cstore.RateLimitSnapshot) *cstore.RateLimitSnapshot {
	var current *cstore.RateLimitSnapshot
	if snapshot, ok := run.RateLimits.Get(); ok {
		current = &snapshot
	}
	if !validRateLimits(value) {
		return current
	}
	snapshot := &cstore.RateLimitSnapshot{ObservedAt: value.ObservedAt, Windows: []cstore.RateLimitSnapshotWindow{}}
	for _, window := range value.Windows {
		snapshot.Windows = append(snapshot.Windows, cstore.RateLimitSnapshotWindow{
			Name:          window.Name,
			UsedPercent:   copied(window.UsedPercent),
			WindowMinutes: copied(window.WindowMinutes),
			ResetsAt:      copied(window.ResetsAt),
		})
	}
	if current != nil && current.ObservedAt > snapshot.ObservedAt {
		return current
	}
	return snapshot
}

func validRateLimits(value *cstore.RateLimitSnapshot) bool {
	if value == nil || !finite(value.ObservedAt) || len(value.Windows) > rateWindowsMax {
		return false
	}
	for _, window := range value.Windows {
		if jsjson.Length(window.Name) > 100 {
			return false
		}
		for _, number := range []*float64{window.UsedPercent, window.WindowMinutes, window.ResetsAt} {
			if number != nil && !finite(*number) {
				return false
			}
		}
	}
	return true
}

func finite(value float64) bool { return !math.IsNaN(value) && !math.IsInf(value, 0) }

func ptr[T any](value T) *T { return &value }

func copied[T any](value *T) *T {
	if value == nil {
		return nil
	}
	return ptr(*value)
}

func valueOr(value *float64) float64 {
	if value == nil {
		return 0
	}
	return *value
}
