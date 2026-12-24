package control

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"regexp"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// StepEvent is what the state machine passes to each step; it carries no authority beyond naming the run and
// conductor, and the steps taken so far.
type StepEvent struct {
	RunID     string
	Conductor string
	Loop      int64
}

// errMalformedEvent is a step event the state machine did not send.
var errMalformedEvent = errors.New("the step event is malformed")

// object is the JSON object of an event; nil when the event is not one.
func object(event json.RawMessage) *jsjson.Object {
	value, err := jsjson.ParseBytes(event)
	if err != nil {
		return nil
	}
	parsed, _ := value.(*jsjson.Object)
	return parsed
}

// boundedText is a member that is a string of min to max code points.
func boundedText(record *jsjson.Object, key string, minimum, maximum int) (string, bool) {
	value, ok := record.String(key)
	if !ok {
		return "", false
	}
	length := jsjson.CodePoints(value)
	return value, length >= minimum && length <= maximum
}

// ParseStepEvent reads a step event strictly: runId (1 to 64 characters), conductor (1 to 80) and loop (an
// integer from 0 to 1,000,000; 0 when absent), and nothing else.
func ParseStepEvent(event json.RawMessage) (StepEvent, error) {
	record := object(event)
	if record == nil {
		return StepEvent{}, errMalformedEvent
	}
	for _, key := range record.Keys() {
		if key != "runId" && key != "conductor" && key != "loop" {
			return StepEvent{}, errMalformedEvent
		}
	}
	runID, ok := boundedText(record, "runId", 1, 64)
	if !ok {
		return StepEvent{}, errMalformedEvent
	}
	conductor, ok := boundedText(record, "conductor", 1, 80)
	if !ok {
		return StepEvent{}, errMalformedEvent
	}
	parsed := StepEvent{RunID: runID, Conductor: conductor}
	if value, present := record.Get("loop"); present {
		loop, ok := value.(float64)
		if !ok || loop != math.Trunc(loop) || loop < 0 || loop > 1_000_000 {
			return StepEvent{}, errMalformedEvent
		}
		parsed.Loop = int64(loop)
	}
	return parsed, nil
}

// StepAnswer is the state machine's next state: the same identity, the step count, and where to go next; Until
// is, for a wait, when the next step comes, as the state machine's timestamp, and null otherwise.
type StepAnswer struct {
	RunID     string     `json:"runId"`
	Conductor string     `json:"conductor"`
	Loop      int64      `json:"loop"`
	Next      ports.Next `json:"next"`
	Until     *string    `json:"until"`
}

// ConductorStep is one step of a run's conductor, invoked by that run's Step Functions execution. After
// HandoverSteps steps the run is handed to a new conductor, which continues it, and this one ends — but for work
// that has to stop, which this conductor's next step stops. What the step observed — ended runs, first rounds,
// spans, merges, agent traces — is sent before it returns, for telemetryWait at most; nothing sends for it once
// the invocation ends. A malformed event is refused before anything runs.
func ConductorStep(ctx context.Context, s *services.Services, event json.RawMessage, conductors ports.ConductorPort,
	sliceMS int64, telemetryWait time.Duration) (StepAnswer, error) {
	return conductorStep(ctx, s.Runs, s.FactoryTelemetry, event, conductors, sliceMS, telemetryWait)
}

// stepRuns is what a conductor step asks of the runs service.
type stepRuns interface {
	Advance(ctx context.Context, id, conductor string, sliceMS int64) (ports.StepOutcome, error)
	Handover(ctx context.Context, id, conductor string, conductors ports.ConductorPort) (bool, error)
}

// sender sends the telemetry a step queued.
type sender interface{ Send(wait time.Duration) }

func conductorStep(ctx context.Context, runs stepRuns, telemetry sender, event json.RawMessage, conductors ports.ConductorPort,
	sliceMS int64, telemetryWait time.Duration) (StepAnswer, error) {
	step, err := ParseStepEvent(event)
	if err != nil {
		return StepAnswer{}, err
	}
	outcome, err := func() (ports.StepOutcome, error) {
		defer telemetry.Send(telemetryWait)
		outcome, err := runs.Advance(ctx, step.RunID, step.Conductor, sliceMS)
		if err != nil {
			return outcome, err
		}
		// Work that has to stop stays with this conductor, whose next step stops it (see Runs.Handover).
		if outcome.Next != ports.End && step.Loop+1 >= HandoverSteps {
			handed, err := runs.Handover(ctx, step.RunID, step.Conductor, conductors)
			if err != nil {
				return outcome, err
			}
			if handed {
				outcome = ports.StepOutcome{Next: ports.End}
			}
		}
		return outcome, nil
	}()
	if err != nil {
		return StepAnswer{}, err
	}
	answer := StepAnswer{RunID: step.RunID, Conductor: step.Conductor, Loop: step.Loop + 1, Next: outcome.Next}
	if outcome.Next == ports.Wait {
		until := js.ISOString(float64(outcome.Until))
		answer.Until = &until
	}
	return answer, nil
}

// EndedStatuses are the terminal statuses of a conductor execution whose change starts a pass (see the
// conductor-end rule).
var EndedStatuses = []string{"SUCCEEDED", "FAILED", "TIMED_OUT", "ABORTED"}

// EndedConductor is the conductor whose execution of stateMachineARN the event that started a pass reports as
// ended, or false for any other invocation (the schedule, a change announcement, an execution of another machine,
// one still running, a malformed event). A conductor is its execution's name, so the pass treats it as ended even
// while the running executions still list it. It grants nothing else: at most a run whose conductor this is gets
// a new conductor, which continues it, and a superseded conductor's step changes nothing.
func EndedConductor(event json.RawMessage, stateMachineARN string) (string, bool) {
	record := object(event)
	if record == nil {
		return "", false
	}
	if source, _ := record.String("source"); source != "aws.states" {
		return "", false
	}
	if detailType, _ := record.String("detail-type"); detailType != "Step Functions Execution Status Change" {
		return "", false
	}
	detail, ok := record.Object("detail")
	if !ok {
		return "", false
	}
	machine, ok := detail.String("stateMachineArn")
	if !ok {
		return "", false
	}
	execution, ok := detail.String("executionArn")
	if !ok {
		return "", false
	}
	name, ok := boundedText(detail, "name", 1, 80)
	if !ok {
		return "", false
	}
	status, _ := detail.String("status")
	known := false
	for _, ended := range EndedStatuses {
		known = known || status == ended
	}
	if !known {
		return "", false
	}
	expected := strings.Replace(stateMachineARN, ":stateMachine:", ":execution:", 1) + ":" + name
	if machine != stateMachineARN || execution != expected {
		return "", false
	}
	return name, true
}

// RecordConductorEnd records the conductor whose execution end the event reports (see EndedConductor) as ended on
// the run that still names it (see runshandler.Runs.ConductorsEnded), and answers that conductor; false, recording
// nothing, for any other event. The conductor-end rule delivers each end to the conductor step, which records it
// before the pass of one tick the end starts: the record is canonical, so that pass, and every later tick, judges
// that run's stop as one no conductor follows whatever the running executions still list — also when that pass
// cannot take the controller lease in time and stands by. It grants nothing else: at most the run gets a new
// conductor, which continues it.
func RecordConductorEnd(ctx context.Context, s *services.Services, event json.RawMessage, stateMachineARN string) (string, bool, error) {
	ended, ok := EndedConductor(event, stateMachineARN)
	if !ok {
		return "", false, nil
	}
	if err := s.Runs.ConductorsEnded(ctx, []string{ended}); err != nil {
		return "", false, err
	}
	return ended, true, nil
}

// isoDateTime is an ISO 8601 date and time in UTC with seconds and any fraction of them, as the schedule fills
// it in.
var isoDateTime = regexp.MustCompile(`^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))T(?:(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z))$`)

// ScheduledFor is the instant (milliseconds since the epoch) the schedule started the pass the event invokes for —
// the schedule fills it into its input, as EventBridge Scheduler's scheduled time — or false for any other
// invocation (a change announcement, an execution end, an input the schedule did not fill, a malformed one). It
// only times the pass, which hands over before the next scheduled pass, a minute later; it grants nothing.
func ScheduledFor(event json.RawMessage) (int64, bool) {
	record := object(event)
	if record == nil {
		return 0, false
	}
	at, ok := record.String("scheduledAt")
	if !ok || !isoDateTime.MatchString(at) {
		return 0, false
	}
	parsed := js.DateParse(at)
	if math.IsNaN(parsed) {
		return 0, false
	}
	return int64(parsed), true
}

// IsAnnouncement reports whether the event is a change announcement the API sent (see ports.ControlEventSource);
// anything else in it is ignored.
func IsAnnouncement(event json.RawMessage) bool {
	record := object(event)
	if record == nil {
		return false
	}
	source, _ := record.String("source")
	detailType, _ := record.String("detail-type")
	return source == ports.ControlEventSource && detailType == ports.ControlEventType
}
