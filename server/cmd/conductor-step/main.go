// Command conductor-step is one step of a run's conductor, which the run's Step Functions execution invokes, and
// the notifications the conductor step serves at once (see control.Advance): a change announcement and the end of
// a conductor execution each run a dispatcher pass of one tick.
//
// In Lambda (AWS_LAMBDA_RUNTIME_API set) a step event {"runId","conductor","loop"} answers the state machine's next
// state {"runId","conductor","loop","next","until"}, where next is continue, wait or end and until, for a wait, is
// when the next step comes as an ISO 8601 timestamp (null otherwise); a notification answers the pass's
// {"status":...}. A container keeps its assembled platforms for later invocations; a failed start is tried again
// by the next one. A failure is a function error of type ControlStepFailure whose text is only its category,
// logged as milo_control_step_failed with that code, never a provider's detail; the state machine retries it.
// Elsewhere it reads one event from standard input, runs it against the local installation and prints its answer.
//
// Its settings are the conductor steps' and the dispatcher's (see config.Load) and
// MILO_CONDUCTOR_STATE_MACHINE_ARN, the conductor state machine.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"os"

	"github.com/aws/aws-lambda-go/lambda"
	"github.com/haandol/milo/server/internal/logging"

	"github.com/haandol/milo/server/internal/control"
	"github.com/haandol/milo/server/internal/domain"
)

// failures logs a failure by its entry and code alone.
func failures(log *slog.Logger) control.FailureLog {
	return func(line, entry string, code domain.Code) { log.Error(line, "entry", entry, "code", string(code)) }
}

// handler is the function's handler over the environment.
func handler(lookup func(string) (string, bool), log *slog.Logger) func(context.Context, json.RawMessage) (any, error) {
	stepping := control.Retained(func(ctx context.Context) (*control.Stepper, error) {
		return control.NewStepper(ctx, lookup)
	})
	dispatching := control.Retained(func(ctx context.Context) (*control.Dispatcher, error) {
		return control.NewDispatcher(ctx, lookup)
	})
	return control.ControlEntry("advance", control.Advance(stepping, dispatching), failures(log))
}

// run runs the event read from stdin locally and prints its answer; its exit status is 0 when it ran.
func run(ctx context.Context, lookup func(string) (string, bool), stdin io.Reader, stdout, stderr io.Writer, log *slog.Logger) int {
	event, err := io.ReadAll(io.LimitReader(stdin, 1<<20))
	if err != nil {
		_, _ = fmt.Fprintln(stderr, "The event could not be read.")
		return 1
	}
	answer, err := handler(lookup, log)(ctx, event)
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "The conductor step failed (%s).\n", err)
		return 1
	}
	encoded, _ := json.Marshal(answer)
	_, _ = fmt.Fprintln(stdout, string(encoded))
	return 0
}

func main() {
	log := logging.New(os.Stderr, os.LookupEnv)
	if _, inLambda := os.LookupEnv("AWS_LAMBDA_RUNTIME_API"); inLambda {
		lambda.Start(handler(os.LookupEnv, log))
		return
	}
	os.Exit(run(context.Background(), os.LookupEnv, os.Stdin, os.Stdout, os.Stderr, log))
}
