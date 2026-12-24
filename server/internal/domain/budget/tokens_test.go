package budget

import (
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func tokenRun(id, request string, usage *cstore.Usage, model bool) *cstore.RunsClass {
	run := &cstore.RunsClass{ID: id, ProjectID: "p", Kind: cstore.RunKindChange, RequestID: &request, Usage: usage,
		Status: cstore.RunStatusCompleted, Profile: cstore.Profile{Limits: domain.DefaultLimits}}
	if model {
		name := "gpt-test"
		run.Model = &name
	}
	return run
}

func total(input, output float64, reported *float64) *cstore.Usage {
	return &cstore.Usage{InputTokens: input, OutputTokens: output, TotalTokens: reported}
}

func ptr(value float64) *float64 { return &value }

// A request's model work shares one token count: the reported total of each run, or its input and output where
// none was reported, against the limit its allowance sets or the product default.
func TestTheRunsOfAnAllowanceShareItsTokenLimit(t *testing.T) {
	analysis := tokenRun("a", "r", total(10, 5, ptr(30_000_000)), true)
	change := tokenRun("c", "r", total(6_000_000, 4_000_000, nil), true)
	other := tokenRun("o", "other", total(0, 0, ptr(39_000_000)), true)
	runs := []*cstore.RunsClass{analysis, change, other}
	if tokens, known := Tokens(runs, change); tokens != 40_000_000 || !known {
		t.Fatalf("tokens = %v, %v; want 40000000 known", tokens, known)
	}
	if TokensLeft(runs, change) || !TokensReached(runs, change) {
		t.Error("the allowance at its default limit has tokens left")
	}
	if !TokensLeft(runs, other) || TokensReached(runs, other) {
		t.Error("another request's allowance shares the tokens")
	}
	raised := *change
	raised.Profile.Limits.Tokens = ptr(40_000_001)
	if !TokensLeft([]*cstore.RunsClass{analysis, &raised}, &raised) {
		t.Error("the allowance's own token limit is not the one judged")
	}
	if used, err := AllowanceUsedUp(runs, change, 0); err != nil || !used {
		t.Errorf("used up = %v, %v; want true at the token limit", used, err)
	}
}

// Tokens a model result spent without usage on record are not known: the allowance has none left, yet it reached
// no limit either, and a run without any model result yet spent none.
func TestLostUsageNeverCountsAsNone(t *testing.T) {
	lost := tokenRun("l", "r", nil, true)
	fresh := tokenRun("f", "r", nil, false)
	if _, known := Tokens([]*cstore.RunsClass{fresh}, fresh); !known {
		t.Error("a run without a model result spent unknown tokens")
	}
	runs := []*cstore.RunsClass{lost, fresh}
	if _, known := Tokens(runs, fresh); known {
		t.Fatal("lost usage is known")
	}
	if TokensLeft(runs, fresh) {
		t.Error("an allowance with lost usage has tokens left")
	}
	if TokensReached(runs, fresh) {
		t.Error("lost usage reached the limit")
	}
	if used, err := AllowanceUsedUp(runs, fresh, 0); err != nil || used {
		t.Errorf("used up = %v, %v; lost usage ends nothing", used, err)
	}
}

// The installation's window counts every run in flight, whenever it started, and every other run whose record
// changed within the window, each whole; older ended work and unknown usage add nothing.
func TestTheDailyWindowCountsRunsInFlightAndRecentlyChanged(t *testing.T) {
	const now, window = 10 * 86_400_000, 86_400_000
	at := func(run *cstore.RunsClass, status cstore.RunStatus, updated float64) *cstore.RunsClass {
		run.Status, run.UpdatedAt = status, updated
		return run
	}
	runs := []*cstore.RunsClass{
		at(tokenRun("running", "a", total(0, 0, ptr(100)), true), cstore.RunStatusRunning, now-5*window),
		at(tokenRun("recent", "b", total(10, 0, nil), true), cstore.RunStatusCompleted, now-window),
		at(tokenRun("old", "c", total(0, 0, ptr(1_000)), true), cstore.RunStatusCompleted, now-window-1),
		at(tokenRun("waiting", "d", total(0, 0, ptr(1_000)), true), cstore.AwaitingUser, now-window-1),
		at(tokenRun("lost", "e", nil, true), cstore.RunStatusRunning, now),
	}
	if got := WindowTokens(runs, now, window); got != 110 {
		t.Fatalf("window = %v, want 110", got)
	}
}
