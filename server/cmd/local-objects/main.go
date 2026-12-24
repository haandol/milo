// Command local-objects prepares the development object store for pnpm local:objects: it creates the job
// artifacts bucket with versioning on the development endpoint, keeping one that already exists. Installation
// buckets are made by the deployment, so it refuses a production environment. Its settings are the API's (see
// package persistence).
package main

import (
	"context"
	"errors"
	"fmt"
	"os"

	"github.com/haandol/milo/server/internal/api/persistence"
)

func run(ctx context.Context) error {
	settings, err := persistence.Load(ctx, os.LookupEnv)
	if err != nil {
		return err
	}
	if settings.Production {
		return errors.New("production resources must be configured through the reviewed infrastructure")
	}
	canonical, artifacts, err := persistence.Open(ctx, settings)
	if err != nil {
		return err
	}
	defer canonical.Close()
	return artifacts.InitializeLocal(ctx)
}

func main() {
	if err := run(context.Background()); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Println("Private local object bucket is versioned and ready.")
}
