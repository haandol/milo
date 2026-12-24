// Command runtime is the production AgentCore work runtime. It reads its settings from the environment
// (MILO_MODEL, AWS_REGION or AWS_DEFAULT_REGION, MILO_JOB_S3_ORIGIN, MILO_WORKSPACE_CACHE and
// MILO_RUNTIME_WORKER), serves AgentCore on port 8080 and closes the runtime on SIGTERM or SIGINT. It has no
// switch into the development assembly and accepts no model key.
package main

import (
	"context"
	"os"

	"github.com/haandol/milo/server/internal/runtime/app"
)

func main() {
	settings, err := app.ReadProductionSettings(os.LookupEnv)
	var server *app.Server
	var release func()
	if err == nil {
		server, release, err = app.StartProduction(context.Background(), settings)
	}
	if err != nil {
		// The cause stays out of the log: it may carry a provider's or the environment's detail.
		os.Stderr.WriteString("AgentCore runtime startup failed.\n")
		os.Exit(1)
	}
	<-app.CloseOnSignal(server, release)
}
