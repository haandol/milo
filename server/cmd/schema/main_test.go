package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/persistence"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The tables the canonical schema creates.
var canonicalTables = []string{"audit", "documents", "installation_fence", "leases", "revisions", "secrets", "tokens"}

// bare is one test's schema on the local PostgreSQL with nothing in it, and the database URL that reaches only
// that schema. It is dropped when the test ends; without MILO_TEST_DATABASE_URL a database that cannot be
// reached skips the test, as the API's tests are skipped.
type bare struct {
	t      *testing.T
	name   string
	url    string
	admin  *pgxpool.Pool
	lookup map[string]string
}

func newBare(t *testing.T) *bare {
	t.Helper()
	ctx := context.Background()
	address := apitest.DatabaseURL(t)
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
	b := &bare{t: t, name: "milo_test_" + hex.EncodeToString(suffix), admin: admin}
	if _, err := admin.Exec(ctx, "CREATE SCHEMA "+b.name); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = admin.Exec(context.Background(), "DROP SCHEMA "+b.name+" CASCADE")
		admin.Close()
	})
	parsed, err := url.Parse(address)
	if err != nil {
		t.Fatal(err)
	}
	query := parsed.Query()
	// Only the test's schema: the shared database's public schema may hold an installation's own tables.
	query.Set("search_path", b.name)
	parsed.RawQuery = query.Encode()
	b.url = parsed.String()
	b.lookup = map[string]string{
		"MILO_DATABASE_URL": b.url, "MILO_ENCRYPTION_KEY": apitest.Key, "MILO_DATA_DIR": t.TempDir(),
	}
	return b
}

// environment is the schema's settings with the changes; "-" removes a setting.
func (b *bare) environment(changes map[string]string) persistence.Lookup {
	values := map[string]string{}
	for name, value := range b.lookup {
		values[name] = value
	}
	for name, value := range changes {
		if value == "-" {
			delete(values, name)
		} else {
			values[name] = value
		}
	}
	return func(name string) (string, bool) {
		value, ok := values[name]
		return value, ok
	}
}

// tables are the tables of the test's schema, by name.
func (b *bare) tables() []string {
	b.t.Helper()
	rows, err := b.admin.Query(context.Background(),
		"SELECT table_name FROM information_schema.tables WHERE table_schema=$1 ORDER BY table_name", b.name)
	if err != nil {
		b.t.Fatal(err)
	}
	var names []string
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			b.t.Fatal(err)
		}
		names = append(names, name)
	}
	if err := rows.Err(); err != nil {
		b.t.Fatal(err)
	}
	return names
}

// snapshot is every row of the canonical tables as JSON text.
func (b *bare) snapshot() string {
	b.t.Helper()
	var all []string
	for _, table := range canonicalTables {
		var rows string
		if err := b.admin.QueryRow(context.Background(),
			"SELECT coalesce(json_agg(t ORDER BY t::text)::text, '[]') FROM "+b.name+"."+table+" t").Scan(&rows); err != nil {
			b.t.Fatal(err)
		}
		all = append(all, table+"="+rows)
	}
	return strings.Join(all, "\n")
}

func testContext(t *testing.T) context.Context {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	t.Cleanup(cancel)
	return ctx
}

func quiet() *slog.Logger { return slog.New(slog.NewTextHandler(io.Discard, nil)) }

func code(t *testing.T, err error) domain.Code {
	t.Helper()
	var public *domain.Error
	if !errors.As(err, &public) {
		t.Fatalf("error = %v, want a public failure", err)
	}
	return public.Code
}

func TestCreatesTheSchemaAndKeepsEveryRecordWhenAppliedAgain(t *testing.T) {
	ctx := testContext(t)
	b := newBare(t)
	first, err := migrate(ctx, b.environment(nil))
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(b.tables(), ",") != strings.Join(canonicalTables, ",") {
		t.Fatalf("tables = %v", b.tables())
	}
	// Records of every kind, written through the store, and a fence moved past its first epoch.
	pool, err := pgxpool.New(ctx, b.url)
	if err != nil {
		t.Fatal(err)
	}
	s, err := store.New(ctx, store.Options{EncryptionKey: apitest.Key, Pool: pool})
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		if _, err := s.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", "owner", "projectId", "installation",
			"revision", 0, "createdAt", 1, "updatedAt", 1, "name", "Owner", "operator", true, "enabled", true)), 0); err != nil {
			return err
		}
		if err := s.Audit(ctx, "installation", "owner", "created", "owner", 1); err != nil {
			return err
		}
		if err := s.SaveSecret(ctx, "installation", "credential", store.Credential{Token: "credential-token"}); err != nil {
			return err
		}
		return s.AddToken(ctx, "token", "owner", nil)
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AcquireLease(ctx, "dispatcher", "owner", time.Now().UnixMilli(), 60_000); err != nil {
		t.Fatal(err)
	}
	before := b.snapshot()
	if !strings.Contains(before, `installation_fence=[{"id":1,"epoch":2}]`) {
		t.Fatalf("records before = %s", before)
	}
	second, err := migrate(ctx, b.environment(nil))
	if err != nil {
		t.Fatal(err)
	}
	if after := b.snapshot(); after != before {
		t.Fatalf("records after applying again:\n%s\nbefore:\n%s", after, before)
	}
	if first != second || first != (answer{Ready: true, Store: "postgres"}) {
		t.Fatalf("answers %+v and %+v", first, second)
	}
}

func TestTheFunctionAnswersReadyWithItsStore(t *testing.T) {
	ctx := testContext(t)
	b := newBare(t)
	result, err := handler(b.environment(nil), quiet())(ctx)
	if err != nil {
		t.Fatal(err)
	}
	body, err := json.Marshal(result)
	if err != nil {
		t.Fatal(err)
	}
	if string(body) != `{"ready":true,"store":"postgres"}` {
		t.Fatalf("answer = %s", body)
	}
}

func TestRefusesSettingsThatAreNotReadyAndCreatesNothing(t *testing.T) {
	cases := map[string]map[string]string{
		"an unknown environment":            {"MILO_ENVIRONMENT": "staging"},
		"production without the DSQL store": {"MILO_ENVIRONMENT": "production"},
		"production on PostgreSQL":          {"MILO_ENVIRONMENT": "production", "MILO_STORE": "postgres"},
		"no data key":                       {"MILO_ENCRYPTION_KEY": "-"},
		"a malformed data key":              {"MILO_ENCRYPTION_KEY": "abc"},
		"no database":                       {"MILO_DATABASE_URL": ""},
	}
	for name, changes := range cases {
		t.Run(name, func(t *testing.T) {
			ctx := testContext(t)
			b := newBare(t)
			_, err := migrate(ctx, b.environment(changes))
			if code(t, err) != domain.NotReady {
				t.Fatalf("error = %v, want not_ready", err)
			}
			if tables := b.tables(); len(tables) != 0 {
				t.Fatalf("created %v", tables)
			}
			// The function refuses the same way, with nothing but the category.
			_, err = handler(b.environment(changes), quiet())(ctx)
			if err == nil || err.Error() != "not_ready" {
				t.Fatalf("function error = %v", err)
			}
		})
	}
}

func TestAFailedInitializationCarriesNoDetailOrSecret(t *testing.T) {
	ctx := testContext(t)
	b := newBare(t)
	// Nothing listens on port 1: the connection fails with the database driver's own detail.
	unreachable := "postgres://milo:s3cret-password@127.0.0.1:1/milo?search_path=" + b.name
	key := strings.Repeat("ab", 32)
	_, err := handler(b.environment(map[string]string{
		"MILO_DATABASE_URL": unreachable, "MILO_ENCRYPTION_KEY": key,
	}), quiet())(ctx)
	if err == nil || err.Error() != string(domain.InternalError) {
		t.Fatalf("function error = %v", err)
	}
	for _, secret := range []string{"s3cret-password", "127.0.0.1", key, "connect"} {
		if strings.Contains(err.Error(), secret) {
			t.Fatalf("the failure %q carries %q", err.Error(), secret)
		}
	}
}

func TestTheLocalCommandReportsTheSchema(t *testing.T) {
	ctx := testContext(t)
	b := newBare(t)
	var stdout, stderr bytes.Buffer
	if status := run(ctx, b.environment(nil), &stdout, &stderr); status != 0 || stdout.String() != "Canonical database schema is ready.\n" {
		t.Fatalf("status %d, stdout %q, stderr %q", status, stdout.String(), stderr.String())
	}
	stdout.Reset()
	if status := run(ctx, b.environment(map[string]string{"MILO_ENCRYPTION_KEY": "-"}), &stdout, &stderr); status == 0 || stdout.Len() != 0 {
		t.Fatalf("status %d, stdout %q", status, stdout.String())
	}
}
