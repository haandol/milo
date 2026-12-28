// Package runshandler holds the runs feature's services: what a run's rounds keep of what the runtime reported,
// and the removal of an ended request's cached workspace.
package runshandler

import (
	"context"
	"slices"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// hooks are the workspace hooks a round may report, the declared tools' installation first.
var hooks = []rt.HookResultHook{rt.HookResultHookInstallTools, rt.HookResultHookAfterCreate, rt.BeforeRun, rt.AfterRun, rt.BeforeRemove}

var hookStatuses = []rt.HookResultStatus{rt.HookResultStatusPassed, rt.HookResultStatusFailed, rt.HookResultStatusTimedOut}

// hookOutputMax is the longest hook output kept, in UTF-16 code units.
const hookOutputMax = 4_000

// Redactor removes a project's secrets from text, as the canonical store does.
type Redactor interface {
	Redact(ctx context.Context, projectID, text string) (string, error)
}

// RoundHooks are the workspace hooks a round reported, with the declared tools' installation before them, as
// its attempt keeps them: at most twice as many as there are hooks are read, those of an unknown hook or
// status are left out, and each output is redacted against the project's secrets and truncated. Nil when
// none is kept.
func RoundHooks(ctx context.Context, store Redactor, projectID string, reported []rt.HookResult) ([]cstore.HookResult, error) {
	if len(reported) > len(hooks)*2 {
		reported = reported[:len(hooks)*2]
	}
	var kept []cstore.HookResult
	for i := range reported {
		stored, err := StoredHook(ctx, store, projectID, &reported[i])
		if err != nil {
			return nil, err
		}
		if stored != nil {
			kept = append(kept, *stored)
		}
	}
	return kept, nil
}

// StoredHook is one reported workspace hook as it is stored: its output, repository output, redacted against
// the project's secrets and then cut to 4,000 UTF-16 code units. Nil for no hook, and for one of an unknown
// hook or status or a negative duration.
func StoredHook(ctx context.Context, store Redactor, projectID string, hook *rt.HookResult) (*cstore.HookResult, error) {
	if hook == nil || !slices.Contains(hooks, hook.Hook) || !slices.Contains(hookStatuses, hook.Status) || hook.DurationMS < 0 {
		return nil, nil
	}
	output, err := store.Redact(ctx, projectID, hook.Output)
	if err != nil {
		return nil, err
	}
	return &cstore.HookResult{
		Hook:       cstore.HookResultHook(hook.Hook),
		Status:     cstore.HookResultStatus(hook.Status),
		DurationMS: float64(hook.DurationMS),
		Output:     js.PrefixUTF16(output, hookOutputMax),
		NotRun:     hook.NotRun,
	}, nil
}

// HookRecord is a stored hook as a record keeps it: hook, status, durationMs, output, and notRun when it was not
// run; null for none.
func HookRecord(hook *cstore.HookResult) any {
	if hook == nil {
		return nil
	}
	record := jsjson.Obj("hook", string(hook.Hook), "status", string(hook.Status), "durationMs", hook.DurationMS, "output", hook.Output)
	if hook.NotRun != nil && *hook.NotRun {
		record.Set("notRun", true)
	}
	return record
}

// HookRecords are stored hooks as an attempt keeps them.
func HookRecords(stored []cstore.HookResult) []any {
	records := make([]any, len(stored))
	for i := range stored {
		records[i] = HookRecord(&stored[i])
	}
	return records
}
