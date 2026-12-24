// Command dispatcher is the installation's scheduled dispatcher pass (see control.DispatchPass).
//
// In Lambda (AWS_LAMBDA_RUNTIME_API set) each invocation is one pass: EventBridge Scheduler invokes it every
// minute with {"scheduledAt": "<its scheduled time>"}, which only times the pass, and it answers
// {"status":"dispatched"} or {"status":"standby"}. A container keeps its assembled platform for later invocations;
// a failed start is tried again by the next one. A failure is a function error of type ControlStepFailure whose
// text is only its category, logged as milo_control_step_failed with that code, never a provider's detail.
// Elsewhere it runs one pass against the local installation and prints its answer, for development.
//
// Its settings are the dispatcher's (see config.Load with the leased controller's options) and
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
func handler(lookup func(string) (string, bool), log *slog.Logger) func(context.Context, json.RawMessage) (control.Answer, error) {
	dispatching := control.Retained(func(ctx context.Context) (*control.Dispatcher, error) {
		return control.NewDispatcher(ctx, lookup)
	})
	return control.ControlEntry("dispatch", control.Dispatch(dispatching), failures(log))
}

// run runs one pass locally and prints its answer; its exit status is 0 when the pass ran.
func run(ctx context.Context, lookup func(string) (string, bool), stdout, stderr io.Writer, log *slog.Logger) int {
	answer, err := handler(lookup, log)(ctx, json.RawMessage(`{}`))
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "The dispatcher pass failed (%s).\n", err)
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
	os.Exit(run(context.Background(), os.LookupEnv, os.Stdout, os.Stderr, log))
}
