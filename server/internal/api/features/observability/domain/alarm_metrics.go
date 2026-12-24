// Package observabilitydomain holds the observability feature's pure rules: the alarm gauges the control
// service reads from canonical state and writes as alarm metrics (see telemetry.RecordAlarmMetrics), and the
// agent traces of the rounds that call a model.
package observabilitydomain

import (
	"math"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/telemetry"
)

// AlarmGauges are the installation's alarm gauges from canonical state.
type AlarmGauges struct {
	// WorkInFlight: the runs queued, running or awaiting an external result.
	WorkInFlight float64
	// EndsAwaitingConfirmation: runs whose end could not be confirmed (unknown, in stage
	// termination_unknown) and commit writes still unknown, the two outcomes an administrator settles once
	// reads cannot.
	EndsAwaitingConfirmation float64
	// InfrastructureFailureStreak: the most consecutive infrastructure failures of a queued run waiting to
	// retry, 0 when none waits.
	InfrastructureFailureStreak float64
}

// Values are the gauges as alarm metric values.
func (g AlarmGauges) Values() telemetry.AlarmMetricValues {
	return telemetry.AlarmMetricValues{
		{Metric: telemetry.WorkInFlight, Value: g.WorkInFlight},
		{Metric: telemetry.EndsAwaitingConfirmation, Value: g.EndsAwaitingConfirmation},
		{Metric: telemetry.InfrastructureFailureStreak, Value: g.InfrastructureFailureStreak},
	}
}

// AlarmGaugesOf reads the alarm gauges from the installation's runs and operations.
func AlarmGaugesOf(runs []cstore.RunsClass, operations []cstore.Operation) AlarmGauges {
	var gauges AlarmGauges
	for _, run := range runs {
		if retry, ok := run.Retry.Get(); ok && run.Status == cstore.RunStatusQueued {
			gauges.InfrastructureFailureStreak = math.Max(gauges.InfrastructureFailureStreak, retry.Failures)
		}
		if slices.Contains(domain.InFlightStatuses, run.Status) {
			gauges.WorkInFlight++
		}
		if run.Status == cstore.RunStatusUnknown && run.Stage == "termination_unknown" {
			gauges.EndsAwaitingConfirmation++
		}
	}
	for _, operation := range operations {
		if operation.State == cstore.OperationStateUnknown && slices.Contains(domain.SettleableWrites, operation.Kind) {
			gauges.EndsAwaitingConfirmation++
		}
	}
	return gauges
}
