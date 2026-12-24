package factoryloopdomain

import (
	"math"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The cases of tests/loop-metrics.test.ts that measure a loop's tension pair. Its last case (the pair a
// product MILO.md names, and the dashboard showing the active profile's) belongs to the profile candidate and
// the observability dashboard.

const now = 1796342400000.0 // 2026-12-04T00:00:00Z

type metricRun struct {
	id, kind, request, status string
	createdAt, updatedAt      float64
	activeMS                  float64
	usage                     *cstore.Usage
	benchmark                 bool
}

func measuredRun(over metricRun) cstore.RunsClass {
	run := cstore.RunsClass{
		ID: over.id, Kind: cstore.RunKind(over.kind), Status: cstore.RunStatusCompleted,
		CreatedAt: now - day, UpdatedAt: now - day, ActiveMS: over.activeMS, Usage: over.usage,
		Attempts: []cstore.RunAttempt{},
	}
	if over.request != "" {
		run.RequestID = str(over.request)
	}
	if over.status != "" {
		run.Status = cstore.RunStatus(over.status)
	}
	if over.createdAt != 0 {
		run.CreatedAt = over.createdAt
	}
	if over.updatedAt != 0 {
		run.UpdatedAt = over.updatedAt
	}
	if over.benchmark {
		run.Benchmark = &cstore.RunBenchmark{}
	}
	return run
}

func pullOf(runID string, state cstore.RemotePullState, at float64) cstore.PullsClass {
	return cstore.PullsClass{RunID: runID, Remote: cstore.RemotePull{State: state}, UpdatedAt: at}
}

func merged(runID string) cstore.PullsClass {
	return pullOf(runID, cstore.RemotePullStateMerged, now-day)
}

func request(id string, state cstore.WorkRequestState) cstore.WorkRequest {
	return cstore.WorkRequest{ID: id, State: state, UpdatedAt: now - day}
}

func requests(ids ...string) []cstore.WorkRequest {
	result := []cstore.WorkRequest{}
	for _, id := range ids {
		result = append(result, request(id, cstore.Ready))
	}
	return result
}

func usage(input, output float64) *cstore.Usage {
	return &cstore.Usage{InputTokens: input, OutputTokens: output}
}

func value(t *testing.T, got *float64, want float64) {
	t.Helper()
	if got == nil || math.Abs(*got-want) > 1e-9 {
		t.Fatalf("got %v, want %v", got, want)
	}
}

func TestMeasuresCompletionAsMergedAmongEndedRequestsAndCostPerMergedRequest(t *testing.T) {
	runs := []cstore.RunsClass{
		measuredRun(metricRun{id: "a", kind: "change", request: "r1", activeMS: 60_000, usage: usage(900, 100)}),
		measuredRun(metricRun{id: "b", kind: "change", request: "r2", status: "failed", activeMS: 120_000, usage: usage(1000, 0)}),
		// The analysis of a merged request counts into its cost.
		measuredRun(metricRun{id: "c", kind: "analysis", request: "r1", activeMS: 60_000, usage: usage(500, 500)}),
		// Outside the window: neither ended nor spent in it.
		measuredRun(metricRun{id: "d", kind: "change", request: "r3", updatedAt: now - 30*day, activeMS: 999_000}),
	}
	measure := TensionMeasure(LoopRecords{Runs: runs, Requests: requests("r1", "r2", "r3"), Pulls: []cstore.PullsClass{merged("a")}},
		now-7*day, now, TensionOptions{})
	if measure.Goal != DefaultMetrics.Goal || measure.Tension != DefaultMetrics.Tension || measure.Ended != 2 || measure.Completed != 1 {
		t.Fatalf("measure %+v", measure)
	}
	value(t, measure.CompletionRate, 0.5)
	// Every ended request's spend over the merged ones: what it took to get one merge.
	value(t, measure.TokensPerCompleted, 3000)
	value(t, measure.ActiveMSPerCompleted, 240_000)
	value(t, measure.RoundsPerCompleted, 0)
	if measure.CiFirstPass != nil {
		t.Fatal("a first-pass share without a judge")
	}
}

func TestCountsTheFactoryLoopsOwnWorkIntoTheFactoryLoopsCostOnly(t *testing.T) {
	runs := []cstore.RunsClass{
		measuredRun(metricRun{id: "a", kind: "change", request: "r1", usage: usage(1000, 0)}),
		measuredRun(metricRun{id: "p", kind: "review", usage: usage(4000, 0), activeMS: 60_000}),
	}
	records := LoopRecords{Runs: runs, Requests: requests("r1"), Pulls: []cstore.PullsClass{merged("a")}}
	value(t, TensionMeasure(records, now-7*day, now, TensionOptions{}).TokensPerCompleted, 1000)
	value(t, TensionMeasure(records, now-7*day, now, TensionOptions{Factory: true}).TokensPerCompleted, 5000)
}

func TestCountsTheTokensARunReportsInTotal(t *testing.T) {
	total := 400.0
	runs := []cstore.RunsClass{measuredRun(metricRun{id: "a", kind: "change", request: "r1",
		usage: &cstore.Usage{InputTokens: 100, OutputTokens: 50, TotalTokens: &total}})}
	value(t, TensionMeasure(LoopRecords{Runs: runs, Requests: requests("r1"), Pulls: []cstore.PullsClass{merged("a")}},
		now-7*day, now, TensionOptions{}).TokensPerCompleted, 400)
}

func TestCountsARequestOnceItsPullRequestIsDecidedNeverAnOpenOneNorASplitParent(t *testing.T) {
	runs := []cstore.RunsClass{
		measuredRun(metricRun{id: "open", kind: "change", request: "r-open"}),
		measuredRun(metricRun{id: "closed", kind: "change", request: "r-closed"}),
		measuredRun(metricRun{id: "s1", kind: "change", request: "r-sub-1"}),
		measuredRun(metricRun{id: "s2", kind: "change", request: "r-sub-2"}),
	}
	measure := TensionMeasure(LoopRecords{
		Runs: runs,
		Requests: []cstore.WorkRequest{
			request("r-open", cstore.Ready), request("r-closed", cstore.Ready),
			request("r-sub-1", cstore.WorkRequestStateDone), request("r-sub-2", cstore.WorkRequestStateDone),
			// The split parent: its subtasks are the requests that merge.
			request("r-parent", cstore.WorkRequestStateDone),
		},
		Pulls: []cstore.PullsClass{
			pullOf("open", cstore.Open, now-day), pullOf("closed", cstore.RemotePullStateClosed, now-day), merged("s1"), merged("s2"),
		},
	}, now-7*day, now, TensionOptions{})
	if measure.Ended != 3 || measure.Completed != 2 {
		t.Fatalf("measure %+v", measure)
	}
	value(t, measure.CompletionRate, 2.0/3)
}

func TestCountsARequestEndedInTheWindowItMergedInOnly(t *testing.T) {
	runs := []cstore.RunsClass{measuredRun(metricRun{id: "a", kind: "change", request: "r1", updatedAt: now - 10*day})}
	records := LoopRecords{Runs: runs, Requests: requests("r1"), Pulls: []cstore.PullsClass{merged("a")}}
	if got := TensionMeasure(records, now-14*day, now-7*day, TensionOptions{}); got.Ended != 0 {
		t.Fatalf("ended %v", got.Ended)
	}
	if got := TensionMeasure(records, now-7*day, now, TensionOptions{}); got.Ended != 1 || got.Completed != 1 {
		t.Fatalf("measure %+v", got)
	}
}

func TestLeavesBothValuesUnknownWhenNothingEnded(t *testing.T) {
	measure := TensionMeasure(LoopRecords{}, now-day, now, TensionOptions{})
	if measure.Ended != 0 || measure.CompletionRate != nil || measure.TokensPerCompleted != nil ||
		measure.ActiveMSPerCompleted != nil || measure.RoundsPerCompleted != nil || measure.CiFirstPass != nil {
		t.Fatalf("measure %+v", measure)
	}
}

func TestEndsARequestByItsLatestChangeOrItsStateAndCountsFirstPassesAndRounds(t *testing.T) {
	runs := []cstore.RunsClass{
		// A cancelled request ends when it was cancelled, whatever its runs.
		measuredRun(metricRun{id: "x", kind: "change", request: "r-cancelled"}),
		// Without a pull request, a request whose latest change failed ended then; an earlier failure does not count.
		measuredRun(metricRun{id: "f1", kind: "change", request: "r-failed", status: "failed", updatedAt: now - 3*day}),
		measuredRun(metricRun{id: "f2", kind: "change", request: "r-running", status: "failed", updatedAt: now - 3*day}),
		measuredRun(metricRun{id: "f3", kind: "change", request: "r-running", status: "running", updatedAt: now - 2*day}),
		// A merged request's change rounds count; a benchmark replay is no product work.
		measuredRun(metricRun{id: "m", kind: "change", request: "r-merged"}),
		measuredRun(metricRun{id: "replay", kind: "change", request: "r-merged", benchmark: true, usage: usage(7000, 0)}),
	}
	runs[4].Attempts = []cstore.RunAttempt{{}, {}, {}}
	cancelled := request("r-cancelled", cstore.WorkRequestStateCancelled)
	records := LoopRecords{
		Runs:     runs,
		Requests: []cstore.WorkRequest{cancelled, request("r-failed", cstore.Ready), request("r-running", cstore.Ready), request("r-merged", cstore.Ready)},
		Pulls:    []cstore.PullsClass{pullOf("m", cstore.RemotePullStateMerged, now-4*day), pullOf("m", cstore.RemotePullStateMerged, now-day)},
	}
	passed := false
	var judged []float64
	measure := TensionMeasure(records, now-7*day, now, TensionOptions{
		Metrics: &cstore.FactoryLoopDefinitionMetrics{Goal: cstore.CiFirstPass, Tension: cstore.Rounds, WindowDays: 7},
		FirstPass: func(pull *cstore.PullsClass, run *cstore.RunsClass) *bool {
			judged = append(judged, pull.UpdatedAt)
			if run.ID != "m" {
				t.Fatalf("judged run %s", run.ID)
			}
			return &passed
		},
	})
	if measure.Ended != 3 || measure.Completed != 1 || measure.Goal != cstore.CiFirstPass || measure.Tension != cstore.Rounds {
		t.Fatalf("measure %+v", measure)
	}
	// The latest merged pull request is the request's merge.
	if len(judged) != 1 || judged[0] != now-day {
		t.Fatalf("judged %v", judged)
	}
	value(t, measure.CiFirstPass, 0)
	value(t, measure.RoundsPerCompleted, 3)
	// The replay counts into the factory loop's cost only.
	value(t, measure.TokensPerCompleted, 0)
	value(t, TensionMeasure(records, now-7*day, now, TensionOptions{Factory: true}).TokensPerCompleted, 7000)
}

// The token limit's tension metric: among the requests that ended in the window, the share whose allowance
// recorded its token limit, merged or not. Unknown usage reaches no limit, and nothing ended is unknown.
func TestSharesTheEndedRequestsTheirTokenLimitStopped(t *testing.T) {
	total := func(tokens float64) *cstore.Usage {
		return &cstore.Usage{InputTokens: 0, OutputTokens: 0, TotalTokens: &tokens}
	}
	runs := []cstore.RunsClass{
		// r1 merged within its limit; r2 failed at it; r3 failed below it; r4 is still open at the limit.
		measuredRun(metricRun{id: "a", kind: "change", request: "r1", usage: total(1_000)}),
		measuredRun(metricRun{id: "b", kind: "analysis", request: "r2", usage: total(30_000_000)}),
		measuredRun(metricRun{id: "c", kind: "change", request: "r2", status: "failed", usage: total(10_000_000)}),
		measuredRun(metricRun{id: "d", kind: "change", request: "r3", status: "failed", usage: total(39_999_999)}),
		measuredRun(metricRun{id: "e", kind: "change", request: "r4", status: "running", usage: total(40_000_000)}),
	}
	records := LoopRecords{Runs: runs, Requests: requests("r1", "r2", "r3", "r4"), Pulls: []cstore.PullsClass{merged("a")}}
	value(t, TokenLimitEnded(records, now-7*day, now), 1.0/3)
	if share := TokenLimitEnded(records, now-30*day, now-20*day); share != nil {
		t.Fatalf("share %v of a window nothing ended in", *share)
	}
}
