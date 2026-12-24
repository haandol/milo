// Command api is the Go API: every HTTP route (internal/api/application) over the composed services and the
// canonical store. Long work is deferred to control jobs.
//
// In Lambda (AWS_LAMBDA_RUNTIME_API set) it serves the Function URL events CloudFront sends its `live` alias,
// signed through Origin Access Control, and streams each answer in the HTTP integration response format
// (internal/api/gateway). Elsewhere it is a local HTTP server (-listen, MILO_API_LISTEN; 127.0.0.1:4320 by
// default) for development.
//
// Its settings are MILO_ENVIRONMENT (production or development), MILO_DATABASE_URL or,
// in production, MILO_STORE=dsql with MILO_DSQL_ENDPOINT, the data key (MILO_ENCRYPTION_KEY, its _FILE, or
// .milo/data-key; in production the MILO_DATA_SECRET_ARN secret), MILO_PUBLIC_URL (or the record
// MILO_PUBLIC_URL_PARAMETER names), and in production the Cognito pool (MILO_COGNITO_ISSUER,
// MILO_COGNITO_CLIENT_ID or the record MILO_COGNITO_CLIENT_ID_PARAMETER names, MILO_COGNITO_DOMAIN, MILO_OPERATOR_SUBJECTS,
// MILO_AGENT_CLIENT_ID and MILO_AGENT_SUBJECT), and the platform settings internal/api/config reads (provider
// origins, the Code Runtime, telemetry, concurrency and the job artifacts).
package main

import (
	"context"
	"errors"
	"flag"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/aws/aws-lambda-go/lambda"
	"github.com/haandol/milo/server/internal/api/gateway"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/logging"
)

func main() {
	log := logging.New(os.Stderr, os.LookupEnv)
	if _, inLambda := os.LookupEnv("AWS_LAMBDA_RUNTIME_API"); inLambda {
		load := func(ctx context.Context) (gateway.Server, error) {
			application, err := bootstrap(ctx, os.LookupEnv)
			if err != nil {
				return nil, err
			}
			return application.app, nil
		}
		lambda.Start(gateway.NewHandler(load, log).Invoke)
		return
	}
	listen := flag.String("listen", envOr("MILO_API_LISTEN", "127.0.0.1:4320"), "local address to serve on")
	flag.Parse()
	if err := serveLocally(*listen, log); err != nil {
		// The cause stays out of the log: it may carry a provider's or the environment's detail.
		log.Error("milo_api_start_failed")
		os.Exit(1)
	}
}

func envOr(name, fallback string) string {
	if value, ok := os.LookupEnv(name); ok {
		return value
	}
	return fallback
}

func serveLocally(listen string, log *slog.Logger) error {
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	application, err := bootstrap(ctx, os.LookupEnv)
	if err != nil {
		return err
	}
	defer application.close()
	host, _, err := net.SplitHostPort(listen)
	if err != nil {
		return err
	}
	public, err := url.Parse(application.publicURL)
	if err != nil {
		return err
	}
	if host != "127.0.0.1" && host != "localhost" && host != "::1" && !application.production && public.Scheme != "https" {
		return errors.New("a public listener requires an HTTPS public URL")
	}
	server := &http.Server{Addr: listen, Handler: httpapp.LocalHandler(application.app, nil), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = server.Shutdown(shutdown)
	}()
	log.Info("milo_api_listening", "address", listen)
	if err := server.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}
