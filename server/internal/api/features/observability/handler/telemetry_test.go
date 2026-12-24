package observabilityhandler

import (
	"context"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/platform/telemetry/telemetrytest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// flushing is a port whose export does what flush says, counting each.
type flushing struct {
	enabled bool
	flushes atomic.Int32
	flush   func()
}

func (p *flushing) Enabled() bool        { return p.enabled }
func (p *flushing) Region() string       { return "" }
func (p *flushing) Emit(telemetry.Batch) {}
func (p *flushing) Flush() {
	p.flushes.Add(1)
	p.flush()
}
func (p *flushing) Query(context.Context, string) telemetry.Value {
	return telemetry.Value{Reason: "fixture"}
}

// tests/lambda.test.ts: an export that never ends is waited for at most the wait; a failing export never reaches
// the caller; an installation that exports nothing sends nothing.
func TestSendQueuedWaitsABoundedTimeOnly(t *testing.T) {
	const wait = 200 * time.Millisecond
	hanging := &flushing{enabled: true, flush: func() { select {} }}
	started := time.Now()
	SendQueued(hanging, wait)
	if elapsed := time.Since(started); elapsed < wait-50*time.Millisecond || elapsed > wait+1500*time.Millisecond {
		t.Errorf("waited %v for a hanging export, want about %v", elapsed, wait)
	}
	if hanging.flushes.Load() != 1 {
		t.Errorf("flushes %d, want 1", hanging.flushes.Load())
	}
	failing := &flushing{enabled: true, flush: func() { panic("provider said: AccessDenied") }}
	SendQueued(failing, wait)
	if failing.flushes.Load() != 1 {
		t.Errorf("flushes %d, want 1", failing.flushes.Load())
	}
	disabled := &flushing{flush: func() {}}
	SendQueued(disabled, wait)
	if disabled.flushes.Load() != 0 {
		t.Error("an installation that exports nothing flushed")
	}
}

// tests/control-step-telemetry.test.ts: an export that answers after four seconds, or fails, is waited for at
// most the step's short wait; a fast one is waited for until it ends. The shared wait is less than four seconds.
func TestSendWaitsForTheExportWithinItsWait(t *testing.T) {
	slow := &flushing{enabled: true, flush: func() { time.Sleep(4 * time.Second) }}
	c, err := platform.NewContext(platform.Dependencies{Telemetry: slow})
	if err != nil {
		t.Fatal(err)
	}
	started := time.Now()
	NewFactoryTelemetry(c).Send(300 * time.Millisecond)
	if elapsed := time.Since(started); elapsed > 300*time.Millisecond+time.Second {
		t.Errorf("waited %v for a slow export", elapsed)
	}
	var done atomic.Bool
	fast := &flushing{enabled: true, flush: func() { time.Sleep(20 * time.Millisecond); done.Store(true) }}
	SendQueued(fast, TelemetryWait)
	if !done.Load() || fast.flushes.Load() != 1 {
		t.Error("the send returned before a fast export ended")
	}
	if TelemetryWait >= 4*time.Second {
		t.Errorf("TelemetryWait %v, want less than four seconds", TelemetryWait)
	}
}

// panicking is a port every call of which fails, as tests/factory-dashboard.test.ts's failing port does.
type panicking struct{ flushing }

func (*panicking) Emit(telemetry.Batch) {
	panic("provider said: AccessDenied for arn:aws:iam::123:role/secret")
}
func (*panicking) Query(context.Context, string) telemetry.Value {
	panic("provider said: AccessDenied for arn:aws:iam::123:role/secret")
}

// tests/factory-dashboard.test.ts ("keeps the canvas and the work unchanged when every telemetry call fails"):
// every emit that fails reaches no caller, and a send that fails returns.
func TestFailingTelemetryNeverReachesTheWork(t *testing.T) {
	port := &panicking{flushing{enabled: true, flush: func() { panic("throttled") }}}
	c, err := platform.NewContext(platform.Dependencies{Telemetry: port, Now: func() int64 { return 1_000 }})
	if err != nil {
		t.Fatal(err)
	}
	factory := NewFactoryTelemetry(c)
	run := &cstore.RunsClass{ID: "run-1", ProjectID: "project-1", Kind: cstore.RunKindChange, Status: cstore.RunStatusCompleted}
	started := 500.0
	factory.RunEnded(run, &started, 0, true, true)
	factory.Merged(&cstore.PullsClass{ProjectID: "project-1"})
	factory.Send(100 * time.Millisecond)
	if port.flushes.Load() != 1 {
		t.Errorf("flushes %d, want 1", port.flushes.Load())
	}
}

// tests/factory-dashboard.test.ts ("keeps the canvas and the work unchanged when every telemetry call fails"): a
// failed read leaves its value unknown with a reason that never carries the provider's text.
func TestAFailedMetricReadIsUnknownWithoutTheProviderText(t *testing.T) {
	value := valueJSON(read(t.Context(), &panicking{}, "up"))
	if got := string(jsjson.MustStringify(value)); got != `{"value":null,"reason":"CloudWatch 지표를 조회할 수 없습니다."}` {
		t.Errorf("value %s", got)
	}
	if strings.Contains(string(jsjson.MustStringify(value)), "AccessDenied") {
		t.Error("the provider's text was shown")
	}
}

// tests/factory-dashboard.test.ts ("reads each value from CloudWatch for the selected project only"): each of the
// five queries names the selected project only; merged counts a day, the first-pass rate a week of passed rounds.
func TestMetricQueriesNameTheProjectOnly(t *testing.T) {
	queries := metricQueries("project-1", "")
	var keys []string
	for _, query := range queries {
		keys = append(keys, query[0])
		if strings.Count(query[1], `"milo.project.id"=`) == 0 ||
			strings.Count(query[1], `"milo.project.id"=`) != strings.Count(query[1], `"milo.project.id"="project-1"`) {
			t.Errorf("%s names another project: %s", query[0], query[1])
		}
		if strings.Contains(query[1], "service.namespace") {
			t.Errorf("%s names a namespace no port gave: %s", query[0], query[1])
		}
	}
	if strings.Join(keys, ",") != "inFlight,awaitingHuman,merged,ciFirstPass,spans" {
		t.Errorf("values %v", keys)
	}
	if !strings.Contains(queries[2][1], "[24h]") || !strings.Contains(queries[3][1], `"milo.outcome"="passed"`) {
		t.Errorf("windows %q", queries)
	}
}

// The first-pass rate counts the same seven days as one week would, passed rounds over all first rounds, each
// day once: offsets 0 to 6 days of one-day ranges on both sides of the division.
func TestTheFirstPassRateCountsSevenConsecutiveDays(t *testing.T) {
	query := metricQueries("project-1", "")[3][1]
	ranges := telemetrytest.Ranges(query)
	if len(ranges) != 2*firstPassDays {
		t.Fatalf("ranges %v in %s", ranges, query)
	}
	for _, length := range ranges {
		if length != 24*time.Hour {
			t.Fatalf("range %v in %s", length, query)
		}
	}
	passed, all, found := strings.Cut(query, " / ")
	if !found || strings.Count(passed, `"milo.outcome"="passed"`) != firstPassDays || strings.Contains(all, "milo.outcome") {
		t.Fatalf("sides of %s", query)
	}
	for day := 1; day < firstPassDays; day++ {
		offset := "[1d] offset " + strconv.Itoa(day) + "d)"
		if strings.Count(passed, offset) != 1 || strings.Count(all, offset) != 1 {
			t.Fatalf("day %d is not counted once on each side: %s", day, query)
		}
	}
	if strings.Contains(query, "offset 7d") || strings.Count(query, "[1d])") != 2 {
		t.Fatalf("days of %s", query)
	}
}

// Live CloudWatch rejects a range selector over a day (`Range selector 604800000ms exceeds 86400000ms limit`);
// the local stand-in rejects it the same way, and every header query passes it.
func TestEveryMetricQueryKeepsCloudWatchsRangeLimit(t *testing.T) {
	endpoint := &telemetrytest.PromQL{Value: "0.5"}
	port := telemetry.NewCloudWatch("ap-northeast-1", aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) {
		return aws.Credentials{AccessKeyID: "AKIDEXAMPLE", SecretAccessKey: "secret"}, nil
	}), telemetry.Resource{Source: telemetry.Source{Namespace: "milo", Environment: "production"}, Component: telemetry.API},
		endpoint, func() time.Time { return time.Unix(1_700_000_000, 0) })
	rejected := port.Query(t.Context(), `sum(sum_over_time({"milo.factory.first_round"}[7d]))`)
	if rejected.Value != nil || rejected.Reason != "CloudWatch 지표 조회가 거절되었습니다 (400)." {
		t.Fatalf("a week-long range = %+v, want the live rejection", rejected)
	}
	for _, query := range metricQueries("project-1", "milo") {
		if value := read(t.Context(), port, query[1]); value.Value == nil {
			t.Errorf("%s = %q: %s", query[0], value.Reason, query[1])
		}
	}
}

// Two installations in one account each read only their own metrics: every selector of every query names the
// namespace the exporter sends as `service.namespace`.
func TestMetricQueriesNameTheInstallationNamespace(t *testing.T) {
	port := telemetry.NewCloudWatch("ap-northeast-1", nil,
		telemetry.Resource{Source: telemetry.Source{Namespace: "milo-two", Environment: "production"}, Component: telemetry.API}, nil, nil)
	namespace := telemetry.NamespaceOf(port)
	if namespace != "milo-two" || telemetry.NamespaceOf(telemetry.Disabled{}) != "" {
		t.Fatalf("namespace %q", namespace)
	}
	for _, query := range metricQueries("project-1", namespace) {
		selectors := strings.Count(query[1], `"milo.project.id"=`)
		if strings.Count(query[1], `"@resource.service.namespace"="milo-two"}`)+
			strings.Count(query[1], `"@resource.service.namespace"="milo-two","milo.outcome"`) != selectors {
			t.Errorf("%s does not name the namespace in each of its %d selectors: %s", query[0], selectors, query[1])
		}
	}
}
