package factoryloopdomain

import (
	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/budget"
)

const day = 24 * 60 * 60_000

// LoopRecords are the canonical records a loop's tension pair is measured from.
type LoopRecords struct {
	Runs     []cstore.RunsClass
	Requests []cstore.WorkRequest
	Pulls    []cstore.PullsClass
}

// TensionOptions shape a measure. Metrics is the pair it measures (nil: DefaultMetrics). Factory adds the
// factory loop's own work that started in the window to the cost. FirstPass says, for a merged pull request
// and its run, whether its required CI passed on the first head (nil when that cannot be established).
type TensionOptions struct {
	Metrics   *cstore.FactoryLoopDefinitionMetrics
	Factory   bool
	FirstPass func(pull *cstore.PullsClass, run *cstore.RunsClass) *bool
}

// tokens are a run's model tokens, counted as every other token figure of a management screen counts them.
func tokens(run *cstore.RunsClass) float64 {
	if run.Usage == nil {
		return 0
	}
	return runsdomain.TotalTokens(*run.Usage)
}

// TensionMeasure is the measure of the window [from, to). A request ends once, when its work is decided: its
// pull request merged, or every one closed without a merge, it was cancelled or needs no change, or its latest
// change failed or was cancelled without any pull request; one whose pull request is still open has not
// ended, and a split parent (or a done request without runs of its own) is never a request here. Completion is
// the share of the requests that ended in the window that merged; cost is the tokens, active time and (for
// merged requests' change runs) rounds every ended request's product runs spent, per merged request. Benchmark
// replays and the factory loop's runs are no product work. Every value is nil where nothing ended or merged,
// never 0 or a success.
func TensionMeasure(records LoopRecords, from, to float64, options TensionOptions) cstore.TensionMeasure {
	metrics := LoopMetrics(options.Metrics)
	within := func(at float64) bool { return at >= from && at < to }
	work := productWorkOf(records)
	product := work.runs
	ended := map[string]bool{}
	merged := map[string]bool{}
	var firstPass []bool
	for _, end := range work.ended(records, from, to) {
		ended[end.request.ID] = true
		if end.merge == nil {
			continue
		}
		merged[end.request.ID] = true
		if options.FirstPass != nil {
			if passed := options.FirstPass(end.merge, work.byID[end.merge.RunID]); passed != nil {
				firstPass = append(firstPass, *passed)
			}
		}
	}
	var spentTokens, spentMS, rounds float64
	for _, run := range product {
		if ended[*run.RequestID] {
			spentTokens += tokens(run)
			spentMS += run.ActiveMS
			if run.Kind == cstore.RunKindChange && merged[*run.RequestID] {
				rounds += float64(len(run.Attempts))
			}
		}
	}
	if options.Factory {
		for i := range records.Runs {
			run := &records.Runs[i]
			// By when it started, which later records never move.
			if (FactoryLoopRun(run) || run.Benchmark != nil) && within(run.CreatedAt) {
				spentTokens += tokens(run)
				spentMS += run.ActiveMS
			}
		}
	}
	completed := float64(len(merged))
	per := func(value float64) *float64 {
		if completed == 0 {
			return nil
		}
		value /= completed
		return &value
	}
	measure := cstore.TensionMeasure{
		Goal:                 metrics.Goal,
		Tension:              metrics.Tension,
		Ended:                float64(len(ended)),
		Completed:            completed,
		TokensPerCompleted:   per(spentTokens),
		ActiveMSPerCompleted: per(spentMS),
		RoundsPerCompleted:   per(rounds),
	}
	if len(ended) > 0 {
		rate := completed / float64(len(ended))
		measure.CompletionRate = &rate
	}
	if len(firstPass) > 0 {
		passed := 0.0
		for _, value := range firstPass {
			if value {
				passed++
			}
		}
		rate := passed / float64(len(firstPass))
		measure.CiFirstPass = &rate
	}
	return measure
}

// TokenLimitEnded is the share of the requests whose work ended in [from, to), as TensionMeasure counts them,
// whose last allowance recorded its token limit or more (see budget.TokensReached): the token limit's tension
// metric, which rises when the limit cuts requests short as it lowers their cost. nil when nothing ended;
// tokens that are not on record reach no limit.
func TokenLimitEnded(records LoopRecords, from, to float64) *float64 {
	ended, limited := 0.0, 0.0
	for _, end := range productWorkOf(records).ended(records, from, to) {
		ended++
		var latest *cstore.RunsClass
		for _, run := range end.runs {
			if latest == nil || run.UpdatedAt > latest.UpdatedAt {
				latest = run
			}
		}
		if latest != nil && budget.TokensReached(end.runs, latest) {
			limited++
		}
	}
	if ended == 0 {
		return nil
	}
	share := limited / ended
	return &share
}

// productWork is the product work among records: the runs of requests that are neither benchmark replays nor
// the factory loop's, in record order, those runs by request and by id, and the pull requests they delivered
// by request.
type productWork struct {
	runs    []*cstore.RunsClass
	runsOf  map[string][]*cstore.RunsClass
	byID    map[string]*cstore.RunsClass
	pullsOf map[string][]*cstore.PullsClass
}

// productRun reports whether a run is product work: a request's, neither a benchmark arm nor the factory loop's.
func productRun(run *cstore.RunsClass) bool {
	return run.RequestID != nil && *run.RequestID != "" && run.Benchmark == nil && !FactoryLoopRun(run)
}

func productWorkOf(records LoopRecords) productWork {
	work := productWork{runsOf: map[string][]*cstore.RunsClass{}, byID: map[string]*cstore.RunsClass{}, pullsOf: map[string][]*cstore.PullsClass{}}
	for i := range records.Runs {
		run := &records.Runs[i]
		if !productRun(run) {
			continue
		}
		work.runs = append(work.runs, run)
		work.runsOf[*run.RequestID] = append(work.runsOf[*run.RequestID], run)
		work.byID[run.ID] = run
	}
	for i := range records.Pulls {
		pull := &records.Pulls[i]
		if run, ok := work.byID[pull.RunID]; ok {
			work.pullsOf[*run.RequestID] = append(work.pullsOf[*run.RequestID], pull)
		}
	}
	return work
}

// endedWork is a request whose work ended, with its own product runs and the latest merged pull request (nil
// when none merged).
type endedWork struct {
	request *cstore.WorkRequest
	runs    []*cstore.RunsClass
	merge   *cstore.PullsClass
}

// ended are the requests of records, in record order, whose work ended in [from, to) (see RequestEnd); a split
// parent, and a done request without runs of its own, is never one.
func (w productWork) ended(records LoopRecords, from, to float64) []endedWork {
	var out []endedWork
	for i := range records.Requests {
		request := &records.Requests[i]
		runs, hasRuns := w.runsOf[request.ID]
		if request.State == cstore.Split || (request.State == cstore.WorkRequestStateDone && !hasRuns) {
			continue
		}
		at, merge, ok := RequestEnd(request, runs, w.pullsOf[request.ID])
		if !ok || at < from || at >= to {
			continue
		}
		out = append(out, endedWork{request: request, runs: runs, merge: merge})
	}
	return out
}

// RequestEnd is when a request's work ended, from its own runs and the pull requests they delivered: its pull
// request merged (merge is the latest merged one), it was cancelled or needs no change, every pull request
// closed without a merge, or its latest change failed or was cancelled without any pull request. ended is false
// while none of these holds, a request whose pull request is still open included.
func RequestEnd(request *cstore.WorkRequest, runs []*cstore.RunsClass, pulls []*cstore.PullsClass) (at float64, merge *cstore.PullsClass, ended bool) {
	closed := len(pulls) > 0
	latestClosed := 0.0
	for i, pull := range pulls {
		if pull.Remote.State == cstore.RemotePullStateMerged && (merge == nil || pull.UpdatedAt > merge.UpdatedAt) {
			merge = pull
		}
		if pull.Remote.State != cstore.RemotePullStateClosed {
			closed = false
		}
		if i == 0 || pull.UpdatedAt > latestClosed {
			latestClosed = pull.UpdatedAt
		}
	}
	var latest *cstore.RunsClass
	for _, run := range runs {
		if run.Kind == cstore.RunKindChange && (latest == nil || run.UpdatedAt > latest.UpdatedAt) {
			latest = run
		}
	}
	switch {
	case merge != nil:
		return merge.UpdatedAt, merge, true
	case request.State == cstore.WorkRequestStateCancelled || request.State == cstore.WorkRequestStateNoChange:
		return request.UpdatedAt, nil, true
	case closed:
		return latestClosed, nil, true
	case len(pulls) == 0 && latest != nil &&
		(latest.Status == cstore.RunStatusFailed || latest.Status == cstore.RunStatusCancelled):
		return latest.UpdatedAt, nil, true
	}
	return 0, nil, false
}

// MetricWindow is the window a loop's metrics name (nil: DefaultMetrics), ending at now.
func MetricWindow(metrics *cstore.FactoryLoopDefinitionMetrics, now float64) (from, to float64) {
	return now - LoopMetrics(metrics).WindowDays*day, now
}
