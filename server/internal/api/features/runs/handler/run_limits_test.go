package runshandler

import (
	"context"
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// toEnd invokes the conductor's steps until the work ended, however it ended.
func (w *raceWorld) toEnd(conductor string) *cstore.RunsClass {
	w.t.Helper()
	for range 80 {
		outcome, err := w.runs.Advance(context.Background(), w.runID, conductor, 20_000)
		if err != nil {
			w.t.Fatal(err)
		}
		if outcome.Next == ports.End {
			return w.run()
		}
	}
	w.t.Fatal("the conductor never ended")
	return nil
}

// answered is the runner's recorded answer changed by edit.
func answered(t *testing.T, raw json.RawMessage, edit func(answer *jsjson.Object)) json.RawMessage {
	t.Helper()
	answer := replaytest.Object(t, raw)
	edit(answer)
	return jsjson.MustStringify(answer)
}

// limited sets members of the run's allowance.
func limited(limits ...any) func(run *jsjson.Object) {
	return func(run *jsjson.Object) {
		profile, _ := run.Object("profile")
		own, _ := profile.Object("limits")
		own = own.Clone()
		for i := 0; i < len(limits); i += 2 {
			own.Set(limits[i].(string), limits[i+1])
		}
		run.Set("profile", profile.Clone().Set("limits", own)).Set("budget", jsjson.Obj("id", text(run, "id"), "limits", own))
	}
}

// A build that reaches the request's token limit is the last model work: no evaluation starts, and the change it
// made is kept and handed to publication, which shows it as a draft since no evaluation passed it.
func TestABuildThatReachesTheTokenLimitKeepsItsChangeWithoutAnEvaluation(t *testing.T) {
	t.Parallel()
	for _, item := range []struct {
		name    string
		tokens  float64
		status  cstore.RunStatus
		started int
	}{
		{"at the limit", 998, cstore.RunStatusFailed, 2},
		{"below it", 990, cstore.RunStatusCompleted, 3},
	} {
		t.Run(item.name, func(t *testing.T) {
			t.Parallel()
			w, published := newContendedChange(t, limited("tokens", 1_000))
			// The plan used 2 tokens.
			w.runner.results[1] = answered(t, w.runner.results[1], func(answer *jsjson.Object) {
				answer.Set("usage", jsjson.Obj("inputTokens", item.tokens-1, "outputTokens", 1))
			})
			run := w.toEnd("conductor")
			started, _ := w.runner.counts()
			if run.Status != item.status || started != item.started || published() != 1 || len(run.Changes) == 0 {
				t.Fatalf("status %s, stage %s, started %d, published %d, %d changes", run.Status, run.Stage, started, published(), len(run.Changes))
			}
			if item.status == cstore.RunStatusFailed && run.Stage != "budget_exhausted" {
				t.Fatalf("stage %s", run.Stage)
			}
		})
	}
}

// A build that was interrupted before it reported any usage produced nothing a token limit can count, so the
// request goes on from there once its owner resumes it.
func TestAnInterruptedBuildWithoutUsageLeavesTheWorkResumable(t *testing.T) {
	t.Parallel()
	w, published := newContendedChange(t, nil)
	build := w.runner.results[1]
	interrupted := answered(t, build, func(answer *jsjson.Object) {
		candidate, _ := answer.Object("candidate")
		answer.Set("candidate", candidate.Clone().Set("changes", []any{}).Set("checks", []any{})).
			Set("interrupted", true).Set("usage", nil)
	})
	w.runner.results = []json.RawMessage{w.runner.results[0], interrupted, build, w.runner.results[2]}
	stopped := w.toEnd("conductor")
	if stopped.Status != cstore.RunStatusFailed || published() != 0 {
		t.Fatalf("status %s, stage %s, published %d", stopped.Status, stopped.Stage, published())
	}
	if _, err := w.runs.Resume(context.Background(), w.actor, stopped.ProjectID, stopped.ID, stopped.Revision); err != nil {
		t.Fatal(err)
	}
	if err := w.runs.Tick(context.Background()); err != nil {
		t.Fatal(err)
	}
	if err := w.runs.Idle(context.Background()); err != nil {
		t.Fatal(err)
	}
	if run := w.run(); run.Status != cstore.RunStatusCompleted || published() != 1 {
		t.Fatalf("status %s, stage %s, published %d", run.Status, run.Stage, published())
	}
}

// Every round of a request is one of its history, up to its round limit, and none starts past it.
func TestAChangeKeepsEveryRoundUpToItsRoundLimitAndStartsNoOther(t *testing.T) {
	t.Parallel()
	limit := domain.DefaultLimits.Rounds
	if limit != 20 {
		t.Fatalf("the default round limit is %v", limit)
	}
	w, _ := newContendedChange(t, limited("rounds", float64(limit)))
	build := w.runner.results[1]
	results := []json.RawMessage{w.runner.results[0]}
	// Each round fails in its own way: a failure that repeats stops the work earlier.
	for code := range int(limit) + 1 {
		results = append(results, answered(t, build, func(answer *jsjson.Object) {
			candidate, _ := answer.Object("candidate")
			failed := []any{jsjson.Obj("name", "test", "command", []any{"node", "--test"}, "status", "failed", "exitCode", float64(code+1),
				"durationMs", 1.0, "summary", fmt.Sprintf("Failed with %d.", code+1))}
			answer.Set("candidate", candidate.Clone().Set("checks", failed))
		}))
	}
	w.runner.results = results
	run := w.toEnd("conductor")
	if started, _ := w.runner.counts(); run.Status != cstore.RunStatusFailed || started != 1+int(limit) || len(run.Attempts) != int(limit) {
		t.Fatalf("status %s, stage %s, started %d, %d rounds on record", run.Status, run.Stage, started, len(run.Attempts))
	}
}

// What a probe prints is repository output: a credential of the project in it is neither recorded nor given to
// the next build as evidence.
func TestAProbesOutputLosesTheProjectsCredentials(t *testing.T) {
	t.Parallel()
	const secret = "fixture-provider-credential-4821"
	w, _ := newContendedChange(t, limited("rounds", 1))
	if err := w.w.Store.Atomic(t.Context(), func(ctx context.Context) error {
		return w.w.Store.SaveSecret(ctx, w.run().ProjectID, "fixture-credential", store.Credential{Token: secret})
	}); err != nil {
		t.Fatal(err)
	}
	w.runner.results[2] = answered(t, w.runner.results[2], func(answer *jsjson.Object) {
		assessment, _ := answer.Object("businessAssessment")
		receipt := items(member(assessment, "receipts"))[0].(*jsjson.Object).Clone().
			Set("candidate", jsjson.Obj("status", "failed", "exitCode", 1, "output", "refused with "+secret))
		answer.Set("businessAssessment", assessment.Clone().Set("receipts", []any{receipt}))
	})
	run := w.toEnd("conductor")
	raw, err := w.w.Store.Require(t.Context(), "runs", w.runID)
	if err != nil {
		t.Fatal(err)
	}
	attempts := items(member(replaytest.Object(t, raw), "attempts"))
	if run.Status != cstore.RunStatusFailed || len(attempts) == 0 {
		t.Fatalf("status %s, stage %s, %d rounds", run.Status, run.Stage, len(attempts))
	}
	evidence := asJSON(domain.RepairEvidence(attempts[len(attempts)-1], domain.StallMS))
	if !strings.Contains(string(raw), "refused with ") || !strings.Contains(evidence, "refused with ") {
		t.Fatalf("the probe's output is not on record; evidence %s", evidence)
	}
	if strings.Contains(string(raw), secret) || strings.Contains(evidence, secret) {
		t.Fatal("the credential is on record")
	}
}
