package telemetry

import (
	"strings"
	"testing"
)

// tests/alarm-metrics.test.ts: nothing is recorded where no sink is configured, and a failing writer never
// reaches the caller.
func TestRecordAlarmMetrics(t *testing.T) {
	t.Cleanup(func() { ConfigureAlarmMetrics(nil) })
	var lines []string
	ConfigureAlarmMetrics(&AlarmMetricsSink{Namespace: "milo", Write: func(line string) { lines = append(lines, line) }})
	if !AlarmMetricsEnabled() {
		t.Fatal("a configured sink is not enabled")
	}
	RecordAlarmMetrics(AlarmMetricValues{{WorkInFlight, 3}, {InfrastructureFailureStreak, 0}}, 1_764_400_000_123.6)
	RecordAlarmMetrics(AlarmMetricValues{{WorkInFlight, 1}}, 1)
	RecordAlarmMetrics(nil, 1)
	if len(lines) != 2 || strings.Contains(lines[0], "\n") || !strings.Contains(lines[0], `"Timestamp":1764400000123`) {
		t.Errorf("lines = %v", lines)
	}
	ConfigureAlarmMetrics(nil)
	RecordAlarmMetrics(AlarmMetricValues{{WorkProgressed, 1}}, 1)
	if AlarmMetricsEnabled() || len(lines) != 2 {
		t.Error("metrics are recorded without a sink")
	}
	ConfigureAlarmMetrics(&AlarmMetricsSink{Namespace: "milo", Write: func(string) { panic("EPIPE") }})
	RecordAlarmMetrics(AlarmMetricValues{{WorkProgressed, 1}}, 1)
}
