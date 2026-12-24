package observabilityhandler

import (
	"context"
	"sync"
	"time"

	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/jsjson"
)

// SnapshotInterval is how often a project's gauges are queued at most: about once a minute, as each scheduled
// dispatcher pass does; a pass that starts up to five seconds less than a minute after the one before, as
// invocation latency varies, still queues them.
const SnapshotInterval = 55_000

// TelemetryWait is how long an invocation waits for its queued telemetry to be sent before it returns. An
// export that takes longer goes on without being waited for, and what it has not sent when the invocation ends
// is lost.
const TelemetryWait = 2 * time.Second

// SendQueued sends what the port has queued, waiting at most wait; failures and the rest of a slow export never
// reach the caller. Every invocation calls this before it returns, since nothing sends for it afterwards.
func SendQueued(port telemetry.Port, wait time.Duration) {
	if !port.Enabled() {
		return
	}
	sent := make(chan struct{})
	go func() {
		defer close(sent)
		defer func() { _ = recover() }()
		port.Flush()
	}()
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case <-sent:
	case <-timer.C:
	}
}

// FactoryTelemetry is the metrics and spans of canonical state transitions. Attributes are fixed identifiers and
// closed-set words only; emission is queued without waiting and never affects the work it describes.
type FactoryTelemetry struct {
	ctx *platform.Context
	// snapshots are when each project's gauges were last queued.
	mu        sync.Mutex
	snapshots map[string]int64
}

// NewFactoryTelemetry is the factory telemetry over the context.
func NewFactoryTelemetry(c *platform.Context) *FactoryTelemetry {
	return &FactoryTelemetry{ctx: c, snapshots: map[string]int64{}}
}

// emit queues a batch; a port that fails anyway loses only its data, since the transition it describes is
// already recorded.
func (f *FactoryTelemetry) emit(batch telemetry.Batch) {
	defer func() { _ = recover() }()
	f.ctx.Telemetry.Emit(batch)
}

// spanID is the span of a run's execution segment that ended with the run at its revision.
func spanID(run *cstore.RunsClass) string {
	return platform.Hash(jsjson.Obj("span", run.ID, "revision", run.Revision))[:16]
}

// checks are a run's registered checks and a round's check results as the domain rules read them.
func checks(registered []cstore.DevelopmentCheck, results []cstore.CheckResult) ([]domain.DevelopmentCheck, []domain.CheckResult) {
	checks := make([]domain.DevelopmentCheck, len(registered))
	for i, check := range registered {
		checks[i] = domain.DevelopmentCheck{Name: check.Name, Command: check.Command}
	}
	observed := make([]domain.CheckResult, len(results))
	for i, result := range results {
		var exit *int64
		if result.ExitCode != nil {
			// A recorded exit code that is not a whole number never passes.
			code := int64(*result.ExitCode)
			if float64(code) != *result.ExitCode {
				code = -1
			}
			exit = &code
		}
		observed[i] = domain.CheckResult{Name: result.Name, Command: result.Command, ExitCode: exit,
			Status: rt.ProbeReceiptBaseStatus(result.Status)}
	}
	return checks, observed
}

// RunEnded sends one span for each execution segment of a run, all in the run's trace under its root span, from
// the segment's start (started, nil when the run ended without executing again) to its end, and one count for
// each end it reached. The write that ends the run (firstEnd) also sends the run's root span, named by the run's
// id alone, from the run's creation to that end: a resumed run that ends again sends the same root again, to its
// new end, so a run's trace has one root whichever process ended it. The spans sent are counted.
// firstEnd says this record is the write that ended the run (completed, failed or cancelled); a later write
// that records the same end again passes false, so each end counts once and a resumed run that ends again counts
// again. A code modification counts its first round exactly once, in the step that recorded it (earlierRounds
// 0), by whether that round passed every registered check; a later step, or a resumed run, does not count it
// again. A step whose run was requeued meanwhile, or that detached from a later round, passes ended false and
// reports only that first round; the step or claim that observes the end reports the rest.
func (f *FactoryTelemetry) RunEnded(run *cstore.RunsClass, started *float64, earlierRounds float64, ended, firstEnd bool) {
	kind := observabilitydomain.SpanKind(run)
	project := func(more ...string) map[string]string {
		attributes := map[string]string{"milo.project.id": run.ProjectID}
		for i := 0; i < len(more); i += 2 {
			attributes[more[i]] = more[i+1]
		}
		return attributes
	}
	outcome := "waiting"
	switch {
	case domain.RunEnded(run.Status):
		outcome = string(run.Status)
	case run.Status == cstore.RunStatusUnknown:
		outcome = "unknown"
	}
	at := float64(f.ctx.Now())
	traceID, root := observabilitydomain.RunTraceID(run.ID), observabilitydomain.RunRootSpanID(run.ID)
	segment := started != nil && ended
	endsRun := ended && firstEnd && domain.RunEnded(run.Status)
	points := []telemetry.Point{}
	if exported := btoi(segment) + btoi(endsRun); exported > 0 {
		points = append(points, telemetry.Point{Name: metrics.MetricSpans, Kind: telemetry.Sum, Value: float64(exported),
			Attributes: project(), At: at})
	}
	if segment {
		f.emit(telemetry.Batch{Spans: []telemetry.Span{{
			TraceID:      traceID,
			SpanID:       spanID(run),
			ParentSpanID: root,
			Name:         "milo.run." + kind,
			Start:        *started,
			End:          max(at, *started),
			Attributes:   project("milo.run.kind", kind, "milo.outcome", outcome),
			Failed:       outcome != "completed" && outcome != "waiting",
		}}})
	}
	var roots []telemetry.Span
	if endsRun {
		roots = []telemetry.Span{{
			TraceID:    traceID,
			SpanID:     root,
			Name:       "milo.run",
			Start:      run.CreatedAt,
			End:        max(at, run.CreatedAt),
			Attributes: project("milo.run.kind", kind, "milo.outcome", outcome),
			Failed:     outcome != "completed",
		}}
	}
	if endsRun {
		points = append(points, telemetry.Point{Name: metrics.MetricFinished, Kind: telemetry.Sum, Value: 1,
			Attributes: project("milo.run.kind", kind, "milo.outcome", outcome), At: at})
		// The same end is progress for the alarm on work that waits without any.
		metrics.RecordAlarmMetrics(metrics.AlarmMetricValues{{Metric: metrics.WorkProgressed, Value: 1}}, at)
	}
	if run.Kind == cstore.RunKindChange && run.Benchmark == nil && len(run.Attempts) > 0 && earlierRounds == 0 {
		result := "failed"
		if domain.DevelopmentChecksPassed(checks(run.Profile.Checks, run.Attempts[0].Checks)) {
			result = "passed"
		}
		points = append(points, telemetry.Point{Name: metrics.MetricFirstRound, Kind: telemetry.Sum, Value: 1,
			Attributes: project("milo.outcome", result), At: at})
	}
	f.emit(telemetry.Batch{Points: points, Spans: roots})
}

func btoi(b bool) int {
	if b {
		return 1
	}
	return 0
}

// Merged counts a merge Milo observed, once, by its project and the tier it was judged at; it is progress for
// the alarm on work that waits without any.
func (f *FactoryTelemetry) Merged(pull *cstore.PullsClass) {
	metrics.RecordAlarmMetrics(metrics.AlarmMetricValues{{Metric: metrics.WorkProgressed, Value: 1}},
		float64(f.ctx.Now()))
	attributes := map[string]string{"milo.project.id": pull.ProjectID}
	if judgment, ok := pull.TierJudgment.Get(); ok {
		attributes["milo.tier"] = string(judgment.Tier)
	}
	f.emit(telemetry.Batch{Points: []telemetry.Point{{Name: metrics.MetricMerged, Kind: telemetry.Sum, Value: 1, Attributes: attributes,
		At: float64(f.ctx.Now())}}})
}

// FlakyCI counts the flaky CI records a read added to a pull request, by its project only: a check's name is
// the repository's and never becomes an attribute.
func (f *FactoryTelemetry) FlakyCI(pull *cstore.PullsClass, added int) {
	f.emit(telemetry.Batch{Points: []telemetry.Point{{Name: metrics.MetricFlakyCI, Kind: telemetry.Sum, Value: float64(added),
		Attributes: map[string]string{"milo.project.id": pull.ProjectID}, At: float64(f.ctx.Now())}}})
}

// RoundRecorded sends the agent trace of a round whose outcome is recorded: its model calls, redacted with the
// project's secrets. An installation that exports nothing reads no secret and builds nothing. It never fails.
func (f *FactoryTelemetry) RoundRecorded(ctx context.Context, run *cstore.RunsClass, round runtimeplatform.ModelCallRound) error {
	f.traced(ctx, observabilitydomain.RunSubject(run), round)
	return nil
}

// ValidationRound sends the agent trace of a review round a rubric validation of the policy revision ran for
// its cases, in that validation's own trace, with the same redaction and bounds as a run's rounds. It never
// fails.
func (f *FactoryTelemetry) ValidationRound(ctx context.Context, projectID, policyID string, revision float64, exampleIDs []string,
	round runtimeplatform.ModelCallRound) error {
	f.traced(ctx, observabilitydomain.ValidationSubject(projectID, policyID, revision, exampleIDs), round)
	return nil
}

func (f *FactoryTelemetry) traced(ctx context.Context, subject observabilitydomain.TraceSubject, round runtimeplatform.ModelCallRound) {
	if !f.ctx.Telemetry.Enabled() || len(round.Calls) == 0 {
		return
	}
	// Telemetry never changes the work it describes.
	defer func() { _ = recover() }()
	redact, err := f.ctx.Store.Redactor(ctx, subject.ProjectID)
	if err != nil {
		return
	}
	spans := observabilitydomain.AgentTrace(subject, observabilitydomain.ModelCallRound{WorkID: round.WorkID, Model: round.Model,
		Calls: round.Calls, Interrupted: round.Interrupted}, redact)
	batch := telemetry.Batch{AgentSpans: make([]telemetry.AgentSpan, len(spans))}
	for i, span := range spans {
		attributes := map[string]any{}
		if span.Attributes != nil {
			for _, key := range span.Attributes.Keys() {
				attributes[key], _ = span.Attributes.Get(key)
			}
		}
		parent := ""
		if span.ParentSpanID != nil {
			parent = *span.ParentSpanID
		}
		batch.AgentSpans[i] = telemetry.AgentSpan{TraceID: span.TraceID, SpanID: span.SpanID, ParentSpanID: parent, Name: span.Name,
			Kind: telemetry.SpanKind(span.Kind), Start: span.Start, End: span.End, Attributes: attributes, Failed: span.Failed}
	}
	f.emit(batch)
}

// Send sends what is queued within wait, as SendQueued does.
func (f *FactoryTelemetry) Send(wait time.Duration) { SendQueued(f.ctx.Telemetry, wait) }

// AlarmSnapshot records the installation's alarm gauges (see observabilitydomain.AlarmGaugesOf), its tokens
// over the daily window with its daily cap (see budget.WindowTokens), the factory canary's while it is on (see observabilitydomain.CanaryFailing), and no progress of its own, once each scheduled
// dispatcher pass: their values every minute show the dispatcher runs, and their
// absence that it stopped. A process that records no alarm metrics reads nothing.
func (f *FactoryTelemetry) AlarmSnapshot(ctx context.Context) error {
	if !metrics.AlarmMetricsEnabled() {
		return nil
	}
	runs, _, err := listed[cstore.RunsClass](ctx, f.ctx.Store, "runs", nil)
	if err != nil {
		return err
	}
	operations, _, err := listed[cstore.Operation](ctx, f.ctx.Store, "operations", nil)
	if err != nil {
		return err
	}
	gauges := observabilitydomain.AlarmGaugesOf(values(runs), values(operations))
	recorded := append(gauges.Values(), metrics.AlarmMetricValue{Metric: metrics.WorkProgressed, Value: 0})
	// The installation's tokens over the dispatcher's window, beside the cap they are judged against.
	recorded = append(recorded,
		metrics.AlarmMetricValue{Metric: metrics.DailyTokens,
			Value: budget.WindowTokens(runs, float64(f.ctx.Now()), platform.DailyTokenWindowMS)},
		metrics.AlarmMetricValue{Metric: metrics.DailyTokenLimit, Value: f.ctx.DailyTokenLimit})
	// The factory canary's gauge is recorded only while the canary is on, so an installation without it has no
	// such metric; one whose project's requests cannot be read leaves it out, unknown.
	if projectID := f.ctx.CanaryProject; projectID != "" {
		if requests, _, err := listed[cstore.WorkRequest](ctx, f.ctx.Store, "requests", &projectID); err == nil {
			recorded = append(recorded, metrics.AlarmMetricValue{Metric: metrics.CanaryFailing,
				Value: observabilitydomain.CanaryFailing(requests, f.ctx.Now())})
		}
	}
	metrics.RecordAlarmMetrics(recorded, float64(f.ctx.Now()))
	return nil
}

// Snapshot queues each project's gauges, the factory counts of its canonical state, about once a minute at most
// (see SnapshotInterval); Send exports them. An installation that exports nothing reads nothing.
func (f *FactoryTelemetry) Snapshot(ctx context.Context) error {
	if !f.ctx.Telemetry.Enabled() {
		return nil
	}
	now := f.ctx.Now()
	projects, _, err := listed[cstore.Project](ctx, f.ctx.Store, "projects", nil)
	if err != nil {
		return err
	}
	// Every project's records are read once, unscoped, as the dispatcher tick this runs in has already read them
	// (see platform.Context.Reading), and each due project counts its own.
	var all *records
	for _, project := range projects {
		f.mu.Lock()
		last, seen := f.snapshots[project.ID]
		due := !seen || last <= now-SnapshotInterval
		if due {
			f.snapshots[project.ID] = now
		}
		f.mu.Unlock()
		if !due {
			continue
		}
		if all == nil {
			all = &records{}
			if err := all.load(ctx, f.ctx.Store, nil, true); err != nil {
				return err
			}
		}
		counts := FactoryCounts(ofProject(all.runs, project.ID, func(run *cstore.RunsClass) string { return run.ProjectID }),
			ofProject(all.requests, project.ID, func(request *cstore.WorkRequest) string { return request.ProjectID }),
			ofProject(all.pulls, project.ID, func(pull *cstore.PullsClass) string { return pull.ProjectID }))
		attributes := map[string]string{"milo.project.id": project.ID}
		f.emit(telemetry.Batch{Points: []telemetry.Point{
			{Name: metrics.MetricInFlight, Kind: telemetry.Gauge, Value: counts.InFlight, Attributes: attributes, At: float64(now)},
			{Name: metrics.MetricAwaitingHuman, Kind: telemetry.Gauge, Value: counts.AwaitingHuman, Attributes: attributes, At: float64(now)},
		}})
	}
	return nil
}

// ofProject are the values of the project, in their order: what a list scoped to the project answers.
func ofProject[T any](values []*T, projectID string, project func(*T) string) []*T {
	var kept []*T
	for _, value := range values {
		if project(value) == projectID {
			kept = append(kept, value)
		}
	}
	return kept
}
