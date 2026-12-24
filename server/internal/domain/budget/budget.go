// Package budget holds the rules of a run's execution allowance: which allowance a run draws on, what the runs
// sharing it used, whether it leaves anything to resume with, the active time an ending execution records, and
// how a cancellation request is recorded on a run.
//
// Times are milliseconds since the epoch. The rules read runs as the canonical store keeps them and perform no
// I/O.
package budget

import (
	"math"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// RunBudget is the allowance a run draws on: its own, or for a run that records none, the one its request
// shares across phases and retries, or else the one of its project, kind and source version. An empty request
// id counts as none.
func RunBudget(run *cstore.RunsClass) cstore.RunBudget {
	if run.Budget != nil {
		return *run.Budget
	}
	id := "source:" + run.ProjectID + ":" + string(run.Kind) + ":" + run.SourceSHA
	if run.RequestID != nil && *run.RequestID != "" {
		id = "request:" + *run.RequestID
	}
	return cstore.RunBudget{ID: id, Limits: run.Profile.Limits}
}

// Usage is what the runs of run's project that share its allowance used of it at now: their active time,
// including the live time of each one active now (never negative), and their rounds. Missing usage never
// becomes a fresh allowance: a member whose active time is not a finite non-negative number, whose rounds are
// not a non-negative whole number or whose start is not finite fails with budget_exhausted.
func Usage(runs []*cstore.RunsClass, run *cstore.RunsClass, now float64) (activeMS, rounds float64, err error) {
	budget := RunBudget(run).ID
	for _, member := range runs {
		if member.ProjectID != run.ProjectID || RunBudget(member).ID != budget {
			continue
		}
		if !finite(member.ActiveMS) || member.ActiveMS < 0 || !finite(member.Rounds) || member.Rounds != math.Trunc(member.Rounds) ||
			member.Rounds < 0 || (member.ActiveSince != nil && !finite(*member.ActiveSince)) {
			return 0, 0, domain.NewError(domain.BudgetExhausted)
		}
		activeMS += member.ActiveMS
		if member.ActiveSince != nil {
			activeMS += math.Max(0, now-*member.ActiveSince)
		}
		rounds += member.Rounds
	}
	return activeMS, rounds, nil
}

// AllowanceUsedUp reports whether run's shared allowance leaves nothing to resume it with: its active time or
// its tokens (see TokensReached) used up or, for change work whose next phase is not an evaluation, its rounds. An evaluation of a change run needs
// active time but no round: the build it judges already counted one. It fails as Usage does.
func AllowanceUsedUp(runs []*cstore.RunsClass, run *cstore.RunsClass, now float64) (bool, error) {
	activeMS, rounds, err := Usage(runs, run, now)
	if err != nil {
		return false, err
	}
	limits := RunBudget(run).Limits
	evaluating := run.Phase != nil && *run.Phase == cstore.RunPhaseEvaluating
	return activeMS >= limits.ActiveMS || (run.Kind == cstore.RunKindChange && !evaluating && rounds >= limits.Rounds) ||
		TokensReached(runs, run), nil
}

// TokenLimit is the total tokens limits allow: their own token limit, or domain.DefaultTokenLimit for limits
// that set none.
func TokenLimit(limits cstore.Limits) float64 {
	if limits.Tokens != nil {
		return *limits.Tokens
	}
	return domain.DefaultTokenLimit
}

// TotalTokens is a usage's total tokens: the runner's own total when it reported one, input plus output
// otherwise.
func TotalTokens(usage cstore.Usage) float64 {
	if usage.TotalTokens != nil {
		return *usage.TotalTokens
	}
	return usage.InputTokens + usage.OutputTokens
}

// RecordedTokens is a run's recorded total tokens (see TotalTokens), and 0 for a run without usage. known is
// false when that is not what the run spent: it produced a model result (it names a model or a tool version)
// whose usage is not on record, or its usage is no count.
func RecordedTokens(run *cstore.RunsClass) (tokens float64, known bool) {
	if run.Usage == nil {
		return 0, run.Model == nil && run.ToolVersion == nil
	}
	tokens = TotalTokens(*run.Usage)
	return tokens, finite(tokens) && tokens >= 0
}

// Tokens is what the runs of run's project that share its allowance recorded of their model tokens (see
// RecordedTokens); known is false when any of them spent tokens that are not on record.
func Tokens(runs []*cstore.RunsClass, run *cstore.RunsClass) (tokens float64, known bool) {
	allowance := RunBudget(run).ID
	known = true
	for _, member := range runs {
		if member.ProjectID != run.ProjectID || RunBudget(member).ID != allowance {
			continue
		}
		used, ok := RecordedTokens(member)
		tokens += used
		known = known && ok
	}
	return tokens, known
}

// TokensLeft reports whether run's allowance may start more model work: its recorded tokens are known and
// below its token limit. Tokens that are not on record never count as none.
func TokensLeft(runs []*cstore.RunsClass, run *cstore.RunsClass) bool {
	tokens, known := Tokens(runs, run)
	return known && tokens < TokenLimit(RunBudget(run).Limits)
}

// TokensReached reports whether run's allowance recorded its token limit or more; tokens that are not on
// record reach nothing.
func TokensReached(runs []*cstore.RunsClass, run *cstore.RunsClass) bool {
	tokens, known := Tokens(runs, run)
	return known && tokens >= TokenLimit(RunBudget(run).Limits)
}

// WindowTokens is the installation's token use over the window of windowMS before now: the recorded tokens
// (see RecordedTokens) of every run in flight (domain.InFlightStatuses) or whose record changed within the
// window. A run is counted whole, so one that spans the window's start counts what it spent before it too;
// tokens that are not on record cannot be counted.
func WindowTokens(runs []*cstore.RunsClass, now, windowMS float64) float64 {
	total := 0.0
	for _, run := range runs {
		if !slices.Contains(domain.InFlightStatuses, run.Status) && run.UpdatedAt < now-windowMS {
			continue
		}
		if tokens, known := RecordedTokens(run); known {
			total += tokens
		}
	}
	return total
}

// EndedActiveMS is the active time of run's execution that ends at now: its recorded time and, while it is
// active, the live time since it became so (never negative).
func EndedActiveMS(run *cstore.RunsClass, now float64) float64 {
	active := run.ActiveMS
	if run.ActiveSince != nil {
		active += math.Max(0, now-*run.ActiveSince)
	}
	return active
}

// EndedActiveTime sets on object, run's record, the active time of an execution that ends at now: activeMs
// (see EndedActiveMS), then activeSince null, each member keeping its place when object has it. It is written
// together with the outcome that ends the execution: once that outcome is visible the work may be resumed, and
// the next start must not replace time that was not added yet. It answers object.
func EndedActiveTime(object *jsjson.Object, run *cstore.RunsClass, now float64) *jsjson.Object {
	return object.Set("activeMs", EndedActiveMS(run, now)).Set("activeSince", nil)
}

// CancellationRequested sets on object, run's record, a cancellation request recorded at now: cancelRequested
// true, cancelRequestedAt, then stoppedByHold, each member keeping its place when object has it. The first
// request's time is kept, because the termination deadline of running work counts from it, not from when a
// worker notices the request; a run that records the request without its time takes now. hold marks the
// request's hold as the cause: the run keeps that cause only while every stop recorded on it came from the
// hold, so a person's or a closed source's stop always ends it as cancelled. It answers object.
func CancellationRequested(object *jsjson.Object, run *cstore.RunsClass, now float64, hold bool) *jsjson.Object {
	at := now
	if run.CancelRequested {
		if earlier, ok := run.CancelRequestedAt.Get(); ok {
			at = earlier
		}
	}
	byHold := hold && (!run.CancelRequested || (run.StoppedByHold != nil && *run.StoppedByHold))
	return object.Set("cancelRequested", true).Set("cancelRequestedAt", at).Set("stoppedByHold", byHold)
}

func finite(value float64) bool { return !math.IsNaN(value) && !math.IsInf(value, 0) }
