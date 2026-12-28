// Command worker is the local development controller (see control.RunWorker): one leased process that executes
// admitted work and the periodic pass of the control loop, for bun run dev and the local Compose stack's `worker`
// service. On AWS nothing resident runs — the dispatcher pass and each run's conductor steps run as Lambda (see
// the dispatcher and conductor-step commands) — so in Lambda (AWS_LAMBDA_RUNTIME_API set) and in production it
// does not start.
//
// The process ends when the controller stops, so a lost lease or a failed step is visible: its exit status is then
// 1. SIGTERM or SIGINT closes it within control.ShutdownLimit, after which it exits with status 1 regardless.
package main

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/signal"
	"syscall"
	"time"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	"github.com/haandol/milo/server/internal/control"
)

// statusEvery is how often the process looks whether its controller stopped.
const statusEvery = time.Second

// run starts the worker and runs it until a signal arrives or the controller stops; its exit status is 0 when a
// signal closed it within the limit.
func run(ctx context.Context, lookup func(string) (string, bool), signals <-chan os.Signal, stderr io.Writer) int {
	if _, inLambda := lookup("AWS_LAMBDA_RUNTIME_API"); inLambda {
		_, _ = fmt.Fprintln(stderr, "Worker startup failed.")
		return 1
	}
	worker, err := control.RunWorker(ctx, lookup)
	if err != nil {
		// The cause stays out of the output: it may carry a provider's or the environment's detail.
		_, _ = fmt.Fprintln(stderr, "Worker startup failed.")
		return 1
	}
	ticker := time.NewTicker(statusEvery)
	defer ticker.Stop()
	for {
		select {
		case <-signals:
			closed := make(chan struct{})
			go func() {
				worker.Close()
				close(closed)
			}()
			select {
			case <-closed:
				return 0
			case <-time.After(control.ShutdownLimit):
				return 1
			}
		case <-ticker.C:
			if worker.Controller.Status() == controlhandler.Stopped {
				worker.Close()
				_, _ = fmt.Fprintln(stderr, "The worker's controller stopped.")
				return 1
			}
		}
	}
}

func main() {
	signals := make(chan os.Signal, 1)
	signal.Notify(signals, syscall.SIGTERM, syscall.SIGINT)
	os.Exit(run(context.Background(), os.LookupEnv, signals, os.Stderr))
}
