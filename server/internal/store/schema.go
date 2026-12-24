package store

import (
	"context"
	_ "embed"
	"strings"
)

// Schema is the canonical database schema: statements separated by `;` that each create what is missing and
// change nothing that exists, so applying it again keeps every record.
//
//go:embed schema.sql
var Schema string

// SchemaStatements are the schema's statements in order, each trimmed, without the empty ones.
func SchemaStatements() []string {
	var statements []string
	for _, statement := range strings.Split(Schema, ";") {
		if statement = strings.TrimSpace(statement); statement != "" {
			statements = append(statements, statement)
		}
	}
	return statements
}

// Migrate creates the missing parts of the canonical schema, one statement at a time outside any transaction
// (DSQL runs each schema statement in a transaction of its own), and then checks the store as Open does. It
// deletes and resets nothing.
func (s *Store) Migrate(ctx context.Context) error {
	for _, statement := range SchemaStatements() {
		if _, err := s.pool.Exec(ctx, statement); err != nil {
			return err
		}
	}
	return s.Open(ctx)
}
