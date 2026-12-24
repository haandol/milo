package store

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"net/url"
	"os"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

// The PostgreSQL tests use the loopback database pnpm local:up starts, or MILO_TEST_DATABASE_URL. Each test owns
// one schema made from the canonical schema (Schema) and drops only that schema. Without MILO_TEST_DATABASE_URL a
// database that cannot be reached skips the tests, as the TypeScript store tests are skipped.
const localDatabaseURL = "postgres://milo:milo-local@127.0.0.1:5436/milo"

func databaseURL(t *testing.T) string {
	t.Helper()
	value := os.Getenv("MILO_TEST_DATABASE_URL")
	if value == "" {
		value = localDatabaseURL
	}
	parsed, err := url.Parse(value)
	if err != nil {
		t.Fatal(err)
	}
	if host := parsed.Hostname(); host != "127.0.0.1" && host != "localhost" && host != "::1" {
		t.Fatal("store tests accept loopback test databases only")
	}
	return value
}

type database struct {
	t      *testing.T
	url    string
	schema string
	admin  *pgxpool.Pool
	// searchPath is the schema the stores use, then public as in the TypeScript tests.
	searchPath string
}

// newDatabase creates a schema of its own, with the canonical tables unless bare.
func newDatabase(t *testing.T, bare bool) *database {
	t.Helper()
	ctx := context.Background()
	address := databaseURL(t)
	admin, err := pgxpool.New(ctx, address)
	if err == nil {
		err = admin.Ping(ctx)
	}
	if err != nil {
		if admin != nil {
			admin.Close()
		}
		if os.Getenv("MILO_TEST_DATABASE_URL") == "" {
			t.Skip("the local PostgreSQL is not running (pnpm local:up)")
		}
		t.Fatal(err)
	}
	suffix := make([]byte, 16)
	_, _ = rand.Read(suffix)
	schema := "milo_test_" + hex.EncodeToString(suffix)
	d := &database{t: t, url: address, schema: schema, admin: admin, searchPath: schema + ",public"}
	if _, err := admin.Exec(ctx, "CREATE SCHEMA "+d.schema); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = admin.Exec(context.Background(), "DROP SCHEMA "+d.schema+" CASCADE")
		admin.Close()
	})
	if !bare {
		d.createTables()
	}
	return d
}

func (d *database) createTables() {
	d.t.Helper()
	for _, statement := range SchemaStatements() {
		if _, err := d.admin.Exec(context.Background(), "SET search_path TO "+d.schema+",public; "+statement); err != nil {
			d.t.Fatal(err)
		}
	}
}

func (d *database) pool(connections int32) *pgxpool.Pool {
	d.t.Helper()
	config, err := pgxpool.ParseConfig(d.url)
	if err != nil {
		d.t.Fatal(err)
	}
	config.ConnConfig.RuntimeParams["search_path"] = d.searchPath
	config.ConnConfig.RuntimeParams["application_name"] = d.schema
	config.MaxConns = connections
	pool, err := pgxpool.NewWithConfig(context.Background(), config)
	if err != nil {
		d.t.Fatal(err)
	}
	return pool
}

// store opens a store with its own connections (three, as the TypeScript tests use) on the test's schema.
func (d *database) store(options ...func(*Options)) *Store {
	d.t.Helper()
	settings := Options{EncryptionKey: testKey, Pool: d.pool(3)}
	for _, option := range options {
		option(&settings)
	}
	s, err := New(context.Background(), settings)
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
