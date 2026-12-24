// Command runtime-development is the explicit development assembly of the AgentCore work runtime, for
// Compose: many isolated sessions behind one bearer-authenticated listener on port 8080, with a local object
// store and either a Responses key from a secret file or Bedrock as in production. It starts only with
// MILO_RUNTIME_MODE=development; the production executable has no switch into this mode.
package main

import (
	"os"

	"github.com/haandol/milo/server/internal/runtime/app"
)

func main() {
	settings, err := app.ReadDevelopmentSettings(os.LookupEnv)
	var server *app.Server
	var release func()
	if err == nil {
		server, release, err = app.StartDevelopment(settings)
	}
	if err != nil {
		// The cause stays out of the log: it may carry a secret file's or the environment's detail.
		os.Stderr.WriteString("Development runtime startup failed.\n")
		os.Exit(1)
	}
	<-app.CloseOnSignal(server, release)
}
