package store

import (
	"context"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/store/storetest"
)

// The store tests use the loopback DynamoDB bun run local:up starts, or MILO_TEST_DYNAMODB_ENDPOINT. Each test owns
// one table and deletes only that table (storetest).
type database struct {
	*storetest.Table
	t *testing.T
}

// newDatabase creates a table of its own.
func newDatabase(t *testing.T) *database {
	t.Helper()
	return &database{Table: storetest.New(t), t: t}
}

// store opens a store on the test's table; stores of one database are separate writers, as processes are.
func (d *database) store(options ...func(*Options)) *Store {
	d.t.Helper()
	settings := Options{EncryptionKey: testKey, Table: d.Name, Client: d.Client}
	for _, option := range options {
		option(&settings)
	}
	s, err := New(settings)
	if err != nil {
		d.t.Fatal(err)
	}
	d.t.Cleanup(s.Close)
	return s
}

func testContext(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	t.Cleanup(cancel)
	return ctx
}
