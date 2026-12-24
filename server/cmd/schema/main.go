// Command schema initializes the canonical database schema (store.Schema): it creates what is missing and
// deletes or resets nothing, so it runs before every release and again at will.
//
// In Lambda (AWS_LAMBDA_RUNTIME_API set) it is the installation's IAM-only schema function: each invocation
// initializes the schema and answers {"ready":true,"store":"dsql"} (or "postgres" outside production). A
// failure is a function error whose text is only its category (not_ready, internal_error), never a provider's
// detail, a setting or a secret. Elsewhere it initializes the local database once and prints that the schema
// is ready, for pnpm database migrate.
//
// Its settings are the API's canonical store settings (see package persistence).
package main

import (
	"context"
	"fmt"
	"io"
	"log/slog"
	"os"

	"github.com/aws/aws-lambda-go/lambda"
	"github.com/haandol/milo/server/internal/logging"

	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store"
)

// answer is what a successful initialization answers.
type answer struct {
	Ready bool   `json:"ready"`
	Store string `json:"store"`
}

// failure is a failed initialization as its public category alone.
type failure struct{ code domain.Code }

func (f failure) Error() string { return string(f.code) }

// migrate initializes the schema of the store the environment names.
func migrate(ctx context.Context, lookup persistence.Lookup) (answer, error) {
	settings, err := persistence.Load(ctx, lookup)
	if err != nil {
		return answer{}, err
	}
	canonical, err := store.New(ctx, settings.Store)
	if err != nil {
		return answer{}, err
	}
	defer canonical.Close()
	if err := canonical.Migrate(ctx); err != nil {
		return answer{}, err
	}
	mode := "postgres"
	if settings.Production {
		mode = "dsql"
	}
	return answer{Ready: true, Store: mode}, nil
}

// handler is the function's handler: an initialization per invocation, its failure as its category alone.
func handler(lookup persistence.Lookup, log *slog.Logger) func(context.Context) (answer, error) {
	return func(ctx context.Context) (answer, error) {
		result, err := migrate(ctx, lookup)
		if err != nil {
			code := domain.Safe(err).Code
			log.Error("milo_schema_failed", "code", string(code))
			return answer{}, failure{code}
		}
		return result, nil
	}
}

// run initializes the local schema once; its exit status is 0 when the schema is ready.
func run(ctx context.Context, lookup persistence.Lookup, stdout, stderr io.Writer) int {
	if _, err := migrate(ctx, lookup); err != nil {
		_, _ = fmt.Fprintf(stderr, "The canonical database schema is not ready (%s).\n", domain.Safe(err).Code)
		return 1
	}
	_, _ = fmt.Fprintln(stdout, "Canonical database schema is ready.")
	return 0
}

func main() {
	if _, inLambda := os.LookupEnv("AWS_LAMBDA_RUNTIME_API"); inLambda {
		lambda.Start(handler(os.LookupEnv, logging.New(os.Stderr, os.LookupEnv)))
		return
	}
	os.Exit(run(context.Background(), os.LookupEnv, os.Stdout, os.Stderr))
}
