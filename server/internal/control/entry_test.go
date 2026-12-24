package control

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/config"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

// tests/control-steps.test.ts > a control step container > starts its platform again after a failed start and
// keeps the one that started.
func TestRetainedStartsAgainAfterAFailedStartAndKeepsTheOneThatStarted(t *testing.T) {
	t.Parallel()
	starts := 0
	platform := Retained(func(context.Context) (int, error) {
		starts++
		if starts == 1 {
			return 0, errors.New("The record is not readable yet.")
		}
		return starts, nil
	})
	if _, err := platform(t.Context()); err == nil || !strings.Contains(err.Error(), "not readable") {
		t.Fatalf("first start answered %v, want its failure", err)
	}
	for range 2 {
		if started, err := platform(t.Context()); err != nil || started != 2 {
			t.Fatalf("answered %d, %v; want the second start", started, err)
		}
	}
	if starts != 2 {
		t.Fatalf("%d starts, want 2", starts)
	}
}

// Concurrent invocations of a container share one start (-race).
func TestRetainedSharesOneStartBetweenConcurrentInvocations(t *testing.T) {
	t.Parallel()
	var starts atomic.Int32
	release := make(chan struct{})
	platform := Retained(func(context.Context) (int32, error) {
		<-release
		return starts.Add(1), nil
	})
	var group sync.WaitGroup
	answers := make([]int32, 8)
	for i := range answers {
		group.Go(func() { answers[i], _ = platform(t.Context()) })
	}
	close(release)
	group.Wait()
	for _, answer := range answers {
		if answer != 1 {
			t.Fatalf("answers %v, want every one the single start", answers)
		}
	}
}

const providerFailure = "User: arn:aws:sts::123456789012:assumed-role/milo-worker/step is not authorized to perform: secretsmanager:GetSecretValue"

type loggedFailure struct {
	Line, Entry string
	Code        domain.Code
}

func logInto(lines *[]loggedFailure) FailureLog {
	return func(line, entry string, code domain.Code) { *lines = append(*lines, loggedFailure{line, entry, code}) }
}

// tests/control-step-telemetry.test.ts > errors leaving the control-step Lambda entries > reports a provider failure
// by a fixed code only, and still fails the invocation for its retry.
func TestAControlEntryReportsAProviderFailureByAFixedCodeOnly(t *testing.T) {
	t.Parallel()
	var lines []loggedFailure
	entry := ControlEntry("advance", func(context.Context, json.RawMessage) (StepAnswer, error) {
		return StepAnswer{}, errors.New(providerFailure)
	}, logInto(&lines))
	_, err := entry(t.Context(), json.RawMessage(`{"runId":"run-1","conductor":"conductor-1"}`))
	var failure *ControlStepFailure
	if !errors.As(err, &failure) || failure.Code != domain.InternalError || err.Error() != "internal_error" {
		t.Fatalf("failure %#v, want ControlStepFailure internal_error", err)
	}
	if errors.Unwrap(err) != nil {
		t.Fatal("the failure carries a cause")
	}
	if want := []loggedFailure{{"milo_control_step_failed", "advance", domain.InternalError}}; !reflect.DeepEqual(lines, want) {
		t.Fatalf("logged %v, want %v", lines, want)
	}
	// The function error's type is the failure's type name, as the Node runtime reported the error's name.
	if name := reflect.TypeOf(failure).Elem().Name(); name != "ControlStepFailure" {
		t.Fatalf("type %s", name)
	}
	for _, reported := range []string{err.Error(), string(failure.Code)} {
		for _, leaked := range []string{"arn:aws", "not authorized", "secretsmanager"} {
			if strings.Contains(reported, leaked) {
				t.Fatalf("%q leaks %q", reported, leaked)
			}
		}
	}
}

// tests/control-step-telemetry.test.ts > errors leaving the control-step Lambda entries > keeps a domain failure's
// code and passes a step's answer through unchanged: a failure of a domain category keeps its code, a malformed
// step event fails as a ControlStepFailure, and an answer passes through unchanged. (The case's failing advance of
// a recorded run is ported with the recorded cases.)
func TestAControlEntryKeepsADomainCodeAndPassesAnswersThrough(t *testing.T) {
	t.Parallel()
	var lines []loggedFailure
	entry := ControlEntry("advance", func(context.Context, json.RawMessage) (StepAnswer, error) {
		return StepAnswer{}, domain.NewError(domain.ProviderUnavailable)
	}, logInto(&lines))
	if _, err := entry(t.Context(), nil); err == nil || err.Error() != "provider_unavailable" {
		t.Fatalf("failure %v, want provider_unavailable", err)
	}
	advance := ControlEntry("advance", func(ctx context.Context, event json.RawMessage) (StepAnswer, error) {
		return conductorStep(ctx, nil, nil, event, nil, 50, 0)
	}, logInto(&lines))
	var invalid *ControlStepFailure
	if _, err := advance(t.Context(), json.RawMessage(`{"runId":""}`)); !errors.As(err, &invalid) {
		t.Fatalf("failure %v, want a ControlStepFailure", err)
	}
	answering := ControlEntry("dispatch", func(context.Context, json.RawMessage) (Answer, error) {
		return Answer{Status: Standby}, nil
	}, logInto(&lines))
	answer, err := answering(t.Context(), json.RawMessage(`{}`))
	if err != nil || answer != (Answer{Status: Standby}) {
		t.Fatalf("answered %v, %v", answer, err)
	}
	if encoded, _ := json.Marshal(answer); string(encoded) != `{"status":"standby"}` {
		t.Fatalf("encoded %s", encoded)
	}
	if len(lines) != 2 {
		t.Fatalf("logged %v, want the two failures", lines)
	}
}

// A panic in a handler fails the invocation with internal_error, as a thrown error does.
func TestAControlEntryAnswersAPanicAsAnInternalError(t *testing.T) {
	t.Parallel()
	var lines []loggedFailure
	entry := ControlEntry("dispatch", func(context.Context, json.RawMessage) (Answer, error) { panic(providerFailure) },
		logInto(&lines))
	if _, err := entry(t.Context(), nil); err == nil || err.Error() != "internal_error" {
		t.Fatalf("failure %v", err)
	}
	if len(lines) != 1 || lines[0].Code != domain.InternalError {
		t.Fatalf("logged %v", lines)
	}
}

// tests/dispatch-ticks.test.ts > the instant the schedule started a pass for > is read from the schedule input.
func TestTheScheduledInstantIsReadFromTheScheduleInput(t *testing.T) {
	t.Parallel()
	at, ok := ScheduledFor(json.RawMessage(`{"scheduledAt":"2026-11-26T07:16:00Z"}`))
	if want := int64(js.DateParse("2026-11-26T07:16:00Z")); !ok || at != want {
		t.Fatalf("answered %d, %v; want %d", at, ok, want)
	}
	// Fractions of seconds are read as Date.parse reads them.
	if at, ok := ScheduledFor(json.RawMessage(`{"scheduledAt":"2026-11-26T07:16:00.123456Z","other":1}`)); !ok || at != 1795677360123 {
		t.Fatalf("answered %d, %v", at, ok)
	}
}

// tests/dispatch-ticks.test.ts > the instant the schedule started a pass for > is none for a change announcement,
// an execution end, an input the schedule did not fill or a malformed one.
func TestTheScheduledInstantIsNoneForAnyOtherInvocation(t *testing.T) {
	t.Parallel()
	for _, event := range []string{
		`{}`, `null`, `"scheduled"`,
		`{"source":"milo.control","detail-type":"Milo state changed","detail":{}}`,
		`{"source":"aws.states","detail-type":"Step Functions Execution Status Change","detail":{}}`,
		`{"scheduledAt":"<aws.scheduler.scheduled-time>"}`,
		`{"scheduledAt":1700000000000}`,
		`{"scheduledAt":"yesterday"}`,
		// An offset, a missing second and a date that does not exist are not the schedule's time either.
		`{"scheduledAt":"2026-11-26T07:16:00+09:00"}`,
		`{"scheduledAt":"2026-11-26T07:16Z"}`,
		`{"scheduledAt":"2026-02-29T07:16:00Z"}`,
	} {
		if at, ok := ScheduledFor(json.RawMessage(event)); ok {
			t.Errorf("%s answered %d", event, at)
		}
	}
	if _, ok := ScheduledFor(json.RawMessage(`{"scheduledAt":"2028-02-29T07:16:00Z"}`)); !ok {
		t.Error("a leap day is a scheduled time")
	}
}

const machine = "arn:aws:states:ap-northeast-1:000000000000:stateMachine:milo-conductor"

func executionARN(name, stateMachine string) string {
	return strings.Replace(stateMachine, ":stateMachine:", ":execution:", 1) + ":" + name
}

// executionChange is a Step Functions execution status change as EventBridge delivers it, with detail and the
// envelope changed by the given members.
func executionChange(detail, envelope map[string]any) json.RawMessage {
	event := map[string]any{
		"version": "0", "id": "event-id", "detail-type": "Step Functions Execution Status Change", "source": "aws.states",
		"account": "000000000000", "time": "2026-11-26T00:00:00Z", "region": "ap-northeast-1",
		"resources": []string{executionARN("conductor-1", machine)},
	}
	body := map[string]any{
		"executionArn": executionARN("conductor-1", machine), "stateMachineArn": machine, "name": "conductor-1",
		"status": "FAILED", "startDate": 1, "stopDate": 2, "input": `{"runId":"run-1","conductor":"conductor-1","loop":0}`,
		"output": nil,
	}
	for key, value := range detail {
		body[key] = value
	}
	event["detail"] = body
	for key, value := range envelope {
		event[key] = value
	}
	encoded, _ := json.Marshal(event)
	return encoded
}

// tests/stop-judgement.test.ts > the conductor a Step Functions execution change names > is the execution's name
// once it is SUCCEEDED, FAILED, TIMED_OUT or ABORTED.
func TestAnEndedExecutionNamesItsConductor(t *testing.T) {
	t.Parallel()
	for _, status := range []string{"SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED"} {
		if name, ok := EndedConductor(executionChange(map[string]any{"status": status}, nil), machine); !ok || name != "conductor-1" {
			t.Errorf("%s answered %q, %v", status, name, ok)
		}
	}
}

// tests/stop-judgement.test.ts > the conductor a Step Functions execution change names > is none for the schedule,
// a change announcement, a running execution, another machine or a malformed event.
func TestAnyOtherEventNamesNoEndedConductor(t *testing.T) {
	t.Parallel()
	other := "arn:aws:states:ap-northeast-1:000000000000:stateMachine:another"
	for i, event := range []json.RawMessage{
		json.RawMessage(`{}`), json.RawMessage(`null`), json.RawMessage(`"conductor-1"`),
		json.RawMessage(`{"source":"milo.control","detail-type":"Milo state changed","detail":{}}`),
		executionChange(map[string]any{"status": "RUNNING"}, nil),
		executionChange(map[string]any{"status": "PENDING_REDRIVE"}, nil),
		executionChange(map[string]any{"stateMachineArn": other, "executionArn": executionARN("conductor-1", other)}, nil),
		executionChange(map[string]any{"executionArn": executionARN("conductor-1", other)}, nil),
		executionChange(map[string]any{"executionArn": executionARN("conductor-2", machine)}, nil),
		executionChange(map[string]any{"name": "", "executionArn": executionARN("", machine)}, nil),
		executionChange(map[string]any{"name": strings.Repeat("x", 81), "executionArn": executionARN(strings.Repeat("x", 81), machine)}, nil),
		executionChange(nil, map[string]any{"source": "milo.control"}),
		executionChange(nil, map[string]any{"detail-type": "Step Functions State Machine Status Change"}),
	} {
		if name, ok := EndedConductor(event, machine); ok {
			t.Errorf("event %d answered %q", i, name)
		}
	}
}

// The step event names a run and a conductor and the steps taken, and nothing else; a name is counted in
// characters, as zod counts it.
func TestAStepEventIsReadStrictly(t *testing.T) {
	t.Parallel()
	long := strings.Repeat("가", 64)
	for event, want := range map[string]StepEvent{
		`{"runId":"run-1","conductor":"conductor-1"}`:                     {RunID: "run-1", Conductor: "conductor-1"},
		`{"runId":"run-1","conductor":"conductor-1","loop":1999}`:         {RunID: "run-1", Conductor: "conductor-1", Loop: 1999},
		`{"runId":"` + long + `","conductor":"c","loop":1000000}`:         {RunID: long, Conductor: "c", Loop: 1_000_000},
		`{"loop":0,"conductor":"conductor-1","runId":"run-1"}`:            {RunID: "run-1", Conductor: "conductor-1"},
		`{"runId":"run-1","conductor":"` + strings.Repeat("😀", 80) + `"}`: {RunID: "run-1", Conductor: strings.Repeat("😀", 80)},
		// A lone surrogate is one code point, not the three bytes it is stored in.
		`{"runId":"` + strings.Repeat("r", 63) + `\ud800","conductor":"c"}`: {RunID: strings.Repeat("r", 63) + "\xed\xa0\x80", Conductor: "c"},
	} {
		if got, err := ParseStepEvent(json.RawMessage(event)); err != nil || got != want {
			t.Errorf("%s read as %v, %v", event, got, err)
		}
	}
	for _, event := range []string{
		`{"runId":"run-1","conductor":"conductor-1","actorId":"admin"}`,
		`{"runId":"","conductor":"conductor-1"}`,
		`{"runId":"` + strings.Repeat("r", 65) + `","conductor":"c"}`,
		`{"runId":"` + strings.Repeat("r", 64) + `\ud800","conductor":"c"}`,
		`{"runId":"run-1","conductor":"` + strings.Repeat("c", 81) + `"}`,
		`{"runId":"run-1"}`,
		`{"runId":"run-1","conductor":"c","loop":-1}`,
		`{"runId":"run-1","conductor":"c","loop":1.5}`,
		`{"runId":"run-1","conductor":"c","loop":1000001}`,
		`{"runId":"run-1","conductor":"c","loop":"1"}`,
		`{"runId":"run-1","conductor":"c","loop":null}`,
		`{"runId":1,"conductor":"c"}`,
		`[]`, `null`, `"run-1"`,
	} {
		if got, err := ParseStepEvent(json.RawMessage(event)); err == nil {
			t.Errorf("%s read as %v", event, got)
		}
	}
}

// The state machine reads next and until from the step's answer (packages/infra/src/compute.ts controlSteps:
// Route on $.next, WaitUntil on TimestampPath $.until): the answer keeps the TypeScript members, order and
// timestamp form.
func TestAStepAnswerIsWhatTheStateMachineReads(t *testing.T) {
	t.Parallel()
	until := js.ISOString(float64(1_795_677_360_123))
	encoded, _ := json.Marshal(StepAnswer{RunID: "run-1", Conductor: "conductor-1", Loop: 2, Next: ports.Wait, Until: &until})
	if want := `{"runId":"run-1","conductor":"conductor-1","loop":2,"next":"wait","until":"2026-11-26T07:16:00.123Z"}`; string(encoded) != want {
		t.Fatalf("encoded %s, want %s", encoded, want)
	}
	encoded, _ = json.Marshal(StepAnswer{RunID: "run-1", Conductor: "conductor-1", Loop: 1, Next: ports.Continue})
	if want := `{"runId":"run-1","conductor":"conductor-1","loop":1,"next":"continue","until":null}`; string(encoded) != want {
		t.Fatalf("encoded %s, want %s", encoded, want)
	}
	for ms, want := range map[int64]string{
		0: "1970-01-01T00:00:00.000Z", -1: "1969-12-31T23:59:59.999Z", 253402300800000: "+010000-01-01T00:00:00.000Z",
		-62198755200000: "-000001-01-01T00:00:00.000Z", 1_795_677_360_005: "2026-11-26T07:16:00.005Z",
	} {
		if got := js.ISOString(float64(ms)); got != want {
			t.Errorf("%d: %s, want %s", ms, got, want)
		}
	}
}

// A change announcement is the API's announcement and nothing else.
func TestAChangeAnnouncementIsTheAPIsOnly(t *testing.T) {
	t.Parallel()
	if !IsAnnouncement(json.RawMessage(`{"source":"milo.control","detail-type":"Milo state changed","detail":{"version":1}}`)) {
		t.Fatal("the API's announcement is not one")
	}
	for _, event := range []string{`{}`, `null`, `{"source":"milo.control"}`, `{"source":"aws.states","detail-type":"Milo state changed"}`,
		`{"source":"milo.control","detail-type":"Step Functions Execution Status Change"}`} {
		if IsAnnouncement(json.RawMessage(event)) {
			t.Errorf("%s is an announcement", event)
		}
	}
}

// stepRecorder answers a step's runs calls as given and keeps them.
type stepRecorder struct {
	mu       sync.Mutex
	calls    []string
	outcome  ports.StepOutcome
	handover bool
	sent     int
}

func (r *stepRecorder) Advance(_ context.Context, id, conductor string, sliceMS int64) (ports.StepOutcome, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, "advance "+id+" "+conductor)
	return r.outcome, nil
}

func (r *stepRecorder) Handover(_ context.Context, id, conductor string, _ ports.ConductorPort) (bool, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, "handover "+id+" "+conductor)
	return r.handover, nil
}

// A conductor step hands its run over only once it took HandoverSteps steps and the work goes on, answers end
// when the handover happened, and sends the step's telemetry whatever it answered.
func TestAConductorStepHandsOverAtItsLimitOnly(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		loop     int64
		outcome  ports.StepOutcome
		handover bool
		calls    []string
		next     ports.Next
	}{
		{0, ports.StepOutcome{Next: ports.Continue}, true, []string{"advance run-1 c-1"}, ports.Continue},
		{HandoverSteps - 2, ports.StepOutcome{Next: ports.Continue}, true, []string{"advance run-1 c-1"}, ports.Continue},
		{HandoverSteps - 1, ports.StepOutcome{Next: ports.Continue}, true, []string{"advance run-1 c-1", "handover run-1 c-1"}, ports.End},
		{HandoverSteps - 1, ports.StepOutcome{Next: ports.Continue}, false, []string{"advance run-1 c-1", "handover run-1 c-1"}, ports.Continue},
		{HandoverSteps, ports.StepOutcome{Next: ports.Wait, Until: 1_795_677_360_000}, true, []string{"advance run-1 c-1", "handover run-1 c-1"}, ports.End},
		{HandoverSteps, ports.StepOutcome{Next: ports.End}, true, []string{"advance run-1 c-1"}, ports.End},
	} {
		runs := &stepRecorder{outcome: c.outcome, handover: c.handover}
		telemetry := &sendCounter{}
		event, _ := json.Marshal(map[string]any{"runId": "run-1", "conductor": "c-1", "loop": c.loop})
		answer, err := conductorStep(t.Context(), runs, telemetry, event, nil, 50, 0)
		if err != nil || answer.Next != c.next || answer.Loop != c.loop+1 || !reflect.DeepEqual(runs.calls, c.calls) || telemetry.sent != 1 {
			t.Errorf("loop %d: answered %+v, %v after %v with %d sends", c.loop, answer, err, runs.calls, telemetry.sent)
		}
		if (answer.Until != nil) != (answer.Next == ports.Wait) {
			t.Errorf("loop %d: until %v for %s", c.loop, answer.Until, answer.Next)
		}
	}
}

// sendCounter counts the telemetry sends of a step.
type sendCounter struct{ sent int }

func (s *sendCounter) Send(time.Duration) { s.sent++ }

// The conductor step's entry records a conductor's end and runs a pass of one tick for it, runs such a pass for a
// change announcement, and takes a step for anything else; an event that names a conductor of another machine is
// a step event, which it refuses.
func TestTheConductorStepEntryRoutesEachEvent(t *testing.T) {
	t.Parallel()
	w := newWorld(t, worldOptions{})
	stepper := &Stepper{Platform: &config.Platform{Services: w.services}, Conductors: w.conductors, StateMachine: machine}
	passes := 0
	dispatcher := &Dispatcher{Application: w.app(), Conductors: w.conductors, StateMachine: machine}
	advance := Advance(func(context.Context) (*Stepper, error) { return stepper, nil },
		func(context.Context) (*Dispatcher, error) { passes++; return dispatcher, nil })
	for _, event := range []json.RawMessage{
		executionChange(map[string]any{"status": "ABORTED"}, nil),
		json.RawMessage(`{"source":"milo.control","detail-type":"Milo state changed","detail":{"version":1}}`),
	} {
		answer, err := advance(t.Context(), event)
		if err != nil || answer != (Answer{Status: Dispatched}) {
			t.Fatalf("answered %v, %v", answer, err)
		}
	}
	if passes != 2 {
		t.Fatalf("%d passes", passes)
	}
	other := "arn:aws:states:ap-northeast-1:000000000000:stateMachine:another"
	if _, err := advance(t.Context(), executionChange(map[string]any{"stateMachineArn": other,
		"executionArn": executionARN("conductor-1", other)}, nil)); err == nil || passes != 2 {
		t.Fatalf("another machine's end answered %v after %d passes", err, passes)
	}
	// A step of a run the store does not hold fails as the runs service fails it.
	if _, err := advance(t.Context(), json.RawMessage(`{"runId":"run-1","conductor":"conductor-1","loop":0}`)); err != nil &&
		errorCode(err) == "" {
		t.Fatalf("a step failed with %v", err)
	}
}
