package control

import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/eventbridge"
	"github.com/aws/aws-sdk-go-v2/service/sfn"

	"github.com/haandol/milo/server/internal/api/config"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/domain"
)

// Retained keeps a container's started value for its later invocations. A start that failed — the Code Runtime's
// record not readable yet, a store not reachable — is not kept: the next invocation starts again. Concurrent
// invocations share one start.
func Retained[T any](start func(ctx context.Context) (T, error)) func(ctx context.Context) (T, error) {
	var mu sync.Mutex
	var started *startFlight[T]
	return func(ctx context.Context) (T, error) {
		mu.Lock()
		f := started
		if f == nil {
			f = &startFlight[T]{done: make(chan struct{})}
			started = f
			mu.Unlock()
			f.err = safely(func() error {
				var err error
				f.value, err = start(ctx)
				return err
			})
			if f.err != nil {
				mu.Lock()
				if started == f {
					started = nil
				}
				mu.Unlock()
			}
			close(f.done)
		} else {
			mu.Unlock()
			<-f.done
		}
		return f.value, f.err
	}
}

type startFlight[T any] struct {
	done  chan struct{}
	value T
	err   error
}

// ControlStepFailure is what a control-step entry fails with in place of a failure: a fixed code, never provider
// or request text. Its type name is the function error's type.
type ControlStepFailure struct {
	Code domain.Code
}

func (f *ControlStepFailure) Error() string { return string(f.Code) }

// FailureLog records a control step's failure: the log line and the entry and code it failed with.
type FailureLog func(line, entry string, code domain.Code)

// ControlEntry is a Lambda entry that reports a failure only by a fixed code, in its log line and in what it
// fails with, so no provider message, ARN or request text reaches the function log or the state machine's history.
// Any failure still fails the invocation, so the state machine retries the step as before.
func ControlEntry[T any](entry string, handler func(ctx context.Context, event json.RawMessage) (T, error),
	log FailureLog) func(ctx context.Context, event json.RawMessage) (T, error) {
	return func(ctx context.Context, event json.RawMessage) (T, error) {
		var answer T
		err := safely(func() error {
			var err error
			answer, err = handler(ctx, event)
			return err
		})
		if err != nil {
			code := domain.Safe(err).Code
			log("milo_control_step_failed", entry, code)
			var zero T
			return zero, &ControlStepFailure{Code: code}
		}
		return answer, nil
	}
}

// Dispatcher is what the scheduled pass runs on in a container: its assembled platform, the conductors, the
// conductor state machine and the change announcement.
type Dispatcher struct {
	Application  Application
	Conductors   ports.ConductorPort
	StateMachine string
	Announce     func(ctx context.Context) error
}

// Stepper is what the conductor steps run on in a container.
type Stepper struct {
	Platform     *config.Platform
	Conductors   ports.ConductorPort
	StateMachine string
}

// errNoStateMachine is a deployment that configures no conductor state machine.
var errNoStateMachine = errors.New("the conductor state machine is not configured")

// ConductorMachine is the conductor state machine's ARN, as the deployment configures it in
// MILO_CONDUCTOR_STATE_MACHINE_ARN.
func ConductorMachine(lookup persistence.Lookup) (string, error) {
	arn := lookup.Get("MILO_CONDUCTOR_STATE_MACHINE_ARN", "")
	if arn == "" {
		return "", errNoStateMachine
	}
	return arn, nil
}

// StepFunctions are the conductors of the platform's state machine, called with two attempts at most.
func StepFunctions(p *config.Platform, stateMachine string) ports.ConductorPort {
	client := sfn.NewFromConfig(p.AWS, func(o *sfn.Options) { o.RetryMaxAttempts = 2 })
	return runtimeplatform.NewStepFunctionsConductors(client, stateMachine)
}

// NewDispatcher assembles the dispatcher of the environment: the leased controller's platform (see
// config.Options.Worker), the Step Functions conductors, and the change announcement on the default event bus,
// made once and waited for AnnounceWaitMS at most.
func NewDispatcher(ctx context.Context, lookup persistence.Lookup) (*Dispatcher, error) {
	p, err := config.Load(ctx, lookup, config.Options{Component: telemetry.Dispatcher, Worker: true})
	if err != nil {
		return nil, err
	}
	machine, err := ConductorMachine(lookup)
	if err != nil {
		_ = p.Close(ctx)
		return nil, err
	}
	// The announcement names this installation, whose change rule alone delivers it.
	announce := runtimeplatform.ChangeAnnouncer(eventbridge.NewFromConfig(p.AWS, func(o *eventbridge.Options) { o.RetryMaxAttempts = 1 }),
		config.TelemetryResource(lookup, telemetry.Dispatcher).Namespace)
	return &Dispatcher{
		Application:  Application{Store: p.Store, Services: p.Services},
		Conductors:   StepFunctions(p, machine),
		StateMachine: machine,
		Announce: func(ctx context.Context) error {
			ctx, cancel := context.WithTimeout(ctx, AnnounceWaitMS*time.Millisecond)
			defer cancel()
			return announce(ctx)
		},
	}, nil
}

// NewStepper assembles the conductor steps of the environment: the fenced steps' platform (see
// config.Options.Steps) and the Step Functions conductors.
func NewStepper(ctx context.Context, lookup persistence.Lookup) (*Stepper, error) {
	p, err := config.Load(ctx, lookup, config.Options{Component: telemetry.ConductorStep, Steps: true})
	if err != nil {
		return nil, err
	}
	machine, err := ConductorMachine(lookup)
	if err != nil {
		_ = p.Close(ctx)
		return nil, err
	}
	return &Stepper{Platform: p, Conductors: StepFunctions(p, machine), StateMachine: machine}, nil
}

// Dispatch is the scheduled dispatcher pass's handler. Event fields carry no authority; the only one read is the
// instant the schedule started it for (see ScheduledFor), which only times it. Control jobs that cannot continue
// in a later pass run in a pass of their own, which it announces.
func Dispatch(dispatching func(ctx context.Context) (*Dispatcher, error)) func(ctx context.Context, event json.RawMessage) (Answer, error) {
	return func(ctx context.Context, event json.RawMessage) (Answer, error) {
		d, err := dispatching(ctx)
		if err != nil {
			return Answer{}, err
		}
		options := PassOptions{Announce: d.Announce}
		if at, ok := ScheduledFor(event); ok {
			options.ScheduledAt = &at
		}
		return DispatchPass(ctx, d.Application, d.Conductors, options)
	}
}

// Advance is the handler of one conductor step, and of the notifications the conductor step serves at once, which
// the dispatcher's one pass at a time would hold back: a change announcement starts a pass of one tick without
// project ticks, which dispatches what the change asks for (see DispatchPass), and the end of a conductor execution
// is recorded (see RecordConductorEnd) before such a pass judges and dispatches with it. It answers a StepAnswer or
// a pass's Answer.
func Advance(stepping func(ctx context.Context) (*Stepper, error), dispatching func(ctx context.Context) (*Dispatcher, error)) func(ctx context.Context, event json.RawMessage) (any, error) {
	return func(ctx context.Context, event json.RawMessage) (any, error) {
		step, err := stepping(ctx)
		if err != nil {
			return nil, err
		}
		s := step.Platform.Services
		_, ended, err := RecordConductorEnd(ctx, s, event, step.StateMachine)
		if err != nil {
			return nil, err
		}
		if ended || IsAnnouncement(event) {
			d, err := dispatching(ctx)
			if err != nil {
				return nil, err
			}
			return DispatchPass(ctx, d.Application, d.Conductors, PassOptions{Notified: true})
		}
		return ConductorStep(ctx, s, event, step.Conductors, StepSliceMS, TelemetryWait)
	}
}
