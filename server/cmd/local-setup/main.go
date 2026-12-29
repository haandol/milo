// Command local-setup prepares the development stores for bun run local:up: it creates the canonical table and the
// job artifacts bucket with versioning on the development endpoints, keeping what exists. An installation's are
// made by its deployment, so it refuses a production environment. Its settings are the API's (see package
// persistence).
package main

import (
	"context"
	"fmt"
	"os"

	"github.com/haandol/milo/server/internal/api/persistence"
)

func run(ctx context.Context) error {
	settings, err := persistence.Load(ctx, os.LookupEnv)
	if err != nil {
		return err
	}
	return persistence.InitializeLocal(ctx, settings)
}

func main() {
	if err := run(context.Background()); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Println("The canonical table and the versioned private object bucket are ready.")
}
