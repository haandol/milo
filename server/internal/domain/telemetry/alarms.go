package telemetry

import (
	"math"
	"slices"
	"sync/atomic"

	"github.com/haandol/milo/server/internal/jsjson"
)

// AlarmMetric names one CloudWatch metric Milo's operational alarms watch.
type AlarmMetric string

// The alarm metrics, by the key the control service records them under. The Lambda that observes a value
// writes it as an Embedded Metric Format line in its own log, which CloudWatch Logs turns into the metric, so
// writing one needs no permission. They carry counts only: no project, request, person, repository content or
// secret, and they never gate work.
//
// These are the core telemetry contract's names, which the infrastructure's alarms watch.
const (
	// WorkInFlight (gauge, each scheduled dispatcher pass): runs queued, running or awaiting an external
	// result now.
	WorkInFlight AlarmMetric = "workInFlight"
	// WorkProgressed (count): runs that ended and Milo pull requests merged, each once, by the write that
	// records it; each scheduled dispatcher pass adds 0.
	WorkProgressed AlarmMetric = "workProgressed"
	// EndsAwaitingConfirmation (gauge): run ends and commit writes whose outcome reads could not establish.
	EndsAwaitingConfirmation AlarmMetric = "endsAwaitingConfirmation"
	// InfrastructureFailureStreak (gauge): the most consecutive infrastructure failures of a queued run.
	InfrastructureFailureStreak AlarmMetric = "infrastructureFailureStreak"
	// UnansweredReadStops (count): work a conductor step stopped because its status reads went unanswered
	// for the stall time.
	UnansweredReadStops AlarmMetric = "unansweredReadStops"
	// CanaryFailing (gauge, each scheduled dispatcher pass while the factory canary is on): 1 when the latest
	// judged canary failed or the day's canary could not start, 0 otherwise.
	CanaryFailing AlarmMetric = "canaryFailing"
	// DailyTokens (gauge, each scheduled dispatcher pass): the tokens the installation's runs recorded within
	// the last 24 hours, counted as the dispatcher counts them before it assigns new work.
	DailyTokens AlarmMetric = "dailyTokens"
	// DailyTokenLimit (gauge, each scheduled dispatcher pass): the installation's daily token cap.
	DailyTokenLimit AlarmMetric = "dailyTokenLimit"
)

// alarmMetricNames are the CloudWatch names of the alarm metrics.
var alarmMetricNames = map[AlarmMetric]string{
	WorkInFlight:                "WorkInFlight",
	WorkProgressed:              "WorkProgressed",
	EndsAwaitingConfirmation:    "EndsAwaitingConfirmation",
	InfrastructureFailureStreak: "InfrastructureFailureStreak",
	UnansweredReadStops:         "UnansweredReadStops",
	CanaryFailing:               "CanaryFailing",
	DailyTokens:                 "DailyTokens",
	DailyTokenLimit:             "DailyTokenLimit",
}

// AlarmMetricDimension is the only dimension of the alarm metrics; its value is the installation namespace.
const AlarmMetricDimension = "Installation"

// AlarmMetricsNamespace is the CloudWatch namespace of an installation's alarm metrics.
func AlarmMetricsNamespace(namespace string) string { return "Milo/" + namespace }

// AlarmMetricValue is one recorded value of an alarm metric.
type AlarmMetricValue struct {
	Metric AlarmMetric
	Value  float64
}

// AlarmMetricValues are values in the order they are recorded; a metric named again keeps its first place
// and takes the later value.
type AlarmMetricValues []AlarmMetricValue

// AlarmMetricsSink is where alarm metrics go: the installation namespace they belong to and a writer of one
// log line.
type AlarmMetricsSink struct {
	Namespace string
	Write     func(line string)
}

var sink atomic.Pointer[AlarmMetricsSink]

// ConfigureAlarmMetrics sets where this process writes its alarm metrics, where its platform is assembled: a
// production Lambda writes them to its own log, a local installation or a test nowhere (nil), so nothing is
// recorded.
func ConfigureAlarmMetrics(next *AlarmMetricsSink) { sink.Store(next) }

// AlarmMetricsEnabled reports whether this process records alarm metrics at all; a caller skips reading what
// nobody records.
func AlarmMetricsEnabled() bool { return sink.Load() != nil }

// AlarmMetricsDocument is one Embedded Metric Format document of values at `at` (milliseconds, floored): the
// namespace, the one installation dimension and the metrics' names and counts, and nothing else. Values that
// are not finite numbers, and names that are not alarm metrics, are left out; nil when nothing is left.
func AlarmMetricsDocument(namespace string, values AlarmMetricValues, at float64) *jsjson.Object {
	var keys []AlarmMetric
	latest := map[AlarmMetric]float64{}
	for _, value := range values {
		if !slices.Contains(keys, value.Metric) {
			keys = append(keys, value.Metric)
		}
		latest[value.Metric] = value.Value
	}
	keys = slices.DeleteFunc(keys, func(key AlarmMetric) bool {
		_, known := alarmMetricNames[key]
		value := latest[key]
		return !known || math.IsNaN(value) || math.IsInf(value, 0)
	})
	if len(keys) == 0 {
		return nil
	}
	metrics := make([]any, len(keys))
	for i, key := range keys {
		metrics[i] = jsjson.Obj("Name", alarmMetricNames[key], "Unit", "Count")
	}
	document := jsjson.Obj(
		"_aws", jsjson.Obj(
			"Timestamp", math.Floor(at),
			"CloudWatchMetrics", []any{jsjson.Obj(
				"Namespace", AlarmMetricsNamespace(namespace),
				"Dimensions", []any{[]any{AlarmMetricDimension}},
				"Metrics", metrics,
			)},
		),
		AlarmMetricDimension, namespace,
	)
	for _, key := range keys {
		document.Set(alarmMetricNames[key], latest[key])
	}
	return document
}

// RecordAlarmMetrics writes values at `at` as one EMF line where this process records alarm metrics. It never
// fails or panics: alarm metrics never change the work they describe.
func RecordAlarmMetrics(values AlarmMetricValues, at float64) {
	target := sink.Load()
	if target == nil {
		return
	}
	defer func() { _ = recover() }()
	if document := AlarmMetricsDocument(target.Namespace, values, at); document != nil {
		target.Write(string(jsjson.MustStringify(document)))
	}
}
