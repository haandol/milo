// Package apitest gives the API's tests a canonical store of their own on the local PostgreSQL and a stub
// identity provider, as the store's tests and the TypeScript tests use them. It is imported by tests only.
package apitest

import (
	"bytes"
	"context"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"math/big"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Key is the data key of the test stores.
const Key = "1111111111111111111111111111111111111111111111111111111111111111"

const localDatabaseURL = "postgres://milo:milo-local@127.0.0.1:5436/milo"

// Root is the repository root.
func Root() string {
	_, file, _, _ := runtime.Caller(0)
	return filepath.Join(filepath.Dir(file), "..", "..", "..", "..")
}

// Database is one test's schema on the local PostgreSQL, made from the canonical schema (store.Schema).
type Database struct {
	t      testing.TB
	URL    string
	Schema string

	rowsOnce sync.Once
	rows     *pgxpool.Pool
}

// DatabaseURL is the loopback test database: MILO_TEST_DATABASE_URL, or the one pnpm local:up starts.
func DatabaseURL(t testing.TB) string {
	value := os.Getenv("MILO_TEST_DATABASE_URL")
	if value == "" {
		value = localDatabaseURL
	}
	parsed, err := url.Parse(value)
	if err != nil {
		t.Fatal(err)
	}
	if host := parsed.Hostname(); host != "127.0.0.1" && host != "localhost" && host != "::1" {
		t.Fatal("API tests accept loopback test databases only")
	}
	return value
}

// Test packages run side by side, each with parallel tests, against one local server with a bounded number of
// connections. A schema's work may hold schemaConnections at once (its store's pool of 3, a test's pool of 2 and
// the pool of Rows), the process's administration adminConnections, and reservedConnections stay with the server
// (its superuser reserve, the development API and worker, a psql session).
const (
	schemaConnections   = 6
	adminConnections    = 2
	reservedConnections = 20
)

// schemaBound is how many schemas a test process holds at once: go test runs up to GOMAXPROCS test processes side
// by side (its default -p), so each takes its share of the connections the server allows, at least 4 and at most
// 16.
func schemaBound(maxConnections int) int {
	processes := runtime.GOMAXPROCS(0)
	bound := (maxConnections - reservedConnections - processes*adminConnections) / (processes * schemaConnections)
	return min(max(bound, 4), 16)
}

// admin creates and drops the schemas of this test process on a pool of its own, opened on first use, and bounds
// the schemas the process holds at once. A test that holds a schema, or whose parent test does, takes further ones
// without waiting: only a test without one waits, so tests that each make several schemas never wait on each other.
var admin struct {
	once    sync.Once
	pool    *pgxpool.Pool
	err     error
	bound   chan struct{}
	mu      sync.Mutex
	holders map[string]int
}

func openAdmin(address string) {
	ctx := context.Background()
	config, err := pgxpool.ParseConfig(address)
	if err != nil {
		admin.err = err
		return
	}
	config.MaxConns = adminConnections
	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		admin.err = err
		return
	}
	var limit int
	if err := pool.QueryRow(ctx, "SELECT current_setting('max_connections')::int").Scan(&limit); err != nil {
		pool.Close()
		admin.err = err
		return
	}
	admin.pool = pool
	admin.bound = make(chan struct{}, schemaBound(limit))
	admin.holders = map[string]int{}
}

// hold counts a schema of the test, waiting for a place unless the test or a parent test already holds one; the
// answer gives it back.
func hold(name string) func() {
	admin.mu.Lock()
	held := false
	for holder := range admin.holders {
		if name == holder || strings.HasPrefix(name, holder+"/") {
			held = true
			break
		}
	}
	if !held {
		admin.mu.Unlock()
		admin.bound <- struct{}{}
		admin.mu.Lock()
	}
	admin.holders[name]++
	admin.mu.Unlock()
	return func() {
		admin.mu.Lock()
		if admin.holders[name]--; admin.holders[name] == 0 {
			delete(admin.holders, name)
		}
		admin.mu.Unlock()
		if !held {
			<-admin.bound
		}
	}
}

// NewDatabase creates a schema of the test's own with the canonical tables. Without MILO_TEST_DATABASE_URL a
// database that cannot be reached skips the test, as the store's tests are skipped.
func NewDatabase(t testing.TB) *Database {
	t.Helper()
	address := DatabaseURL(t)
	admin.once.Do(func() { openAdmin(address) })
	if admin.err != nil {
		if os.Getenv("MILO_TEST_DATABASE_URL") == "" {
			t.Skip("the local PostgreSQL is not running (pnpm local:up)")
		}
		t.Fatal(admin.err)
	}
	t.Cleanup(hold(t.Name()))
	suffix := make([]byte, 16)
	_, _ = rand.Read(suffix)
	d := &Database{t: t, URL: address, Schema: "milo_test_" + hex.EncodeToString(suffix)}
	// The schema and its tables are made in one transaction sent at once, whose search path ends with it.
	statements := "BEGIN; CREATE SCHEMA " + d.Schema + "; SET LOCAL search_path TO " + d.Schema + ",public; " +
		strings.Join(store.SchemaStatements(), "; ") + "; COMMIT"
	if _, err := admin.pool.Exec(context.Background(), statements); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if d.rows != nil {
			d.rows.Close()
		}
		_, _ = admin.pool.Exec(context.Background(), "DROP SCHEMA "+d.Schema+" CASCADE")
	})
	return d
}

// Pool is a connection pool on the test's schema.
func (d *Database) Pool(connections int32) *pgxpool.Pool {
	d.t.Helper()
	config, err := pgxpool.ParseConfig(d.URL)
	if err != nil {
		d.t.Fatal(err)
	}
	config.ConnConfig.RuntimeParams["search_path"] = d.Schema + ",public"
	config.MaxConns = connections
	pool, err := pgxpool.NewWithConfig(context.Background(), config)
	if err != nil {
		d.t.Fatal(err)
	}
	return pool
}

// Store opens a canonical store on the test's schema that reads and writes records through the record
// contract, as an installation's store does.
func (d *Database) Store() *store.Store {
	d.t.Helper()
	s, err := store.New(context.Background(), store.Options{EncryptionKey: Key, Pool: d.Pool(3), Records: cstore.Records})
	if err != nil {
		d.t.Fatal(err)
	}
	d.t.Cleanup(s.Close)
	return s
}

// Recorded opens a canonical store on the test's schema without the record contract: it writes a recorded
// state's records as that state holds them, conforming or not, and reads them back as the database holds them,
// members this release does not know included.
func (d *Database) Recorded() *store.Store {
	d.t.Helper()
	s, err := store.New(context.Background(), store.Options{EncryptionKey: Key, Pool: d.Pool(1)})
	if err != nil {
		d.t.Fatal(err)
	}
	d.t.Cleanup(s.Close)
	return s
}

// Rows answers a query on the test's schema as JSON text, one row per element.
func (d *Database) Rows(query string, arguments ...any) string {
	d.t.Helper()
	// One connection answers every Rows of the test; the schema's cleanup closes it.
	d.rowsOnce.Do(func() { d.rows = d.Pool(1) })
	rows, err := d.rows.Query(context.Background(), query, arguments...)
	if err != nil {
		d.t.Fatal(err)
	}
	defer rows.Close()
	var all []map[string]any
	for rows.Next() {
		values, err := rows.Values()
		if err != nil {
			d.t.Fatal(err)
		}
		row := map[string]any{}
		for i, field := range rows.FieldDescriptions() {
			row[field.Name] = values[i]
		}
		all = append(all, row)
	}
	if err := rows.Err(); err != nil {
		d.t.Fatal(err)
	}
	encoded, _ := json.Marshal(all)
	return string(encoded)
}

// Everything is every stored record, revision, audit entry, sealed secret and session, to compare a state
// before and after a refused request.
func (d *Database) Everything() string {
	return d.Rows("SELECT kind,id,revision,body FROM documents ORDER BY kind,id") +
		d.Rows("SELECT kind,id,revision,body FROM revisions ORDER BY kind,id,revision") +
		d.Rows("SELECT * FROM audit ORDER BY sequence") +
		d.Rows("SELECT id,project_id,sealed FROM secrets ORDER BY id") +
		d.Rows("SELECT hash,user_id,expires_at FROM tokens ORDER BY hash")
}

// Keys is an RSA key pair of the stub identity provider.
type Keys struct {
	Private *rsa.PrivateKey
	ID      string
}

// NewKeys makes a 2048-bit key.
func NewKeys(t testing.TB, id string) *Keys {
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	return &Keys{Private: key, ID: id}
}

// JWK is the public key as a JSON Web Key with its kid, alg and use.
func (k *Keys) JWK() *jsjson.Object {
	e := big.NewInt(int64(k.Private.E)).Bytes()
	return jsjson.Obj("kty", "RSA", "n", base64.RawURLEncoding.EncodeToString(k.Private.N.Bytes()),
		"e", base64.RawURLEncoding.EncodeToString(e), "kid", k.ID, "alg", "RS256", "use", "sig")
}

// Segment is base64url of the JSON of a value.
func Segment(value any) string {
	return base64.RawURLEncoding.EncodeToString(jsjson.MustStringify(value))
}

// Sign signs header and claims as a compact RS256 JWT.
func (k *Keys) Sign(header, claims any) string {
	input := Segment(header) + "." + Segment(claims)
	digest := sha256.Sum256([]byte(input))
	signature, err := rsa.SignPKCS1v15(rand.Reader, k.Private, crypto.SHA256, digest[:])
	if err != nil {
		panic(err)
	}
	return input + "." + base64.RawURLEncoding.EncodeToString(signature)
}

// Transport is a programmable stub of the identity provider's endpoints: it answers each request with the
// reply registered for its URL and records every request it saw.
type Transport struct {
	mu      sync.Mutex
	replies map[string]func(*http.Request) (*http.Response, error)
	calls   []Call
}

// Call is one request the stub saw.
type Call struct {
	Method, URL string
	Header      http.Header
	Body        string
}

// NewTransport returns a stub without replies.
func NewTransport() *Transport {
	return &Transport{replies: map[string]func(*http.Request) (*http.Response, error){}}
}

// Reply sets the reply to a URL.
func (s *Transport) Reply(url string, reply func(*http.Request) (*http.Response, error)) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.replies[url] = reply
}

// Calls are the requests seen so far; with a URL, only those to it.
func (s *Transport) Calls(url ...string) []Call {
	s.mu.Lock()
	defer s.mu.Unlock()
	var calls []Call
	for _, call := range s.calls {
		if len(url) == 0 || call.URL == url[0] {
			calls = append(calls, call)
		}
	}
	return calls
}

// RoundTrip answers a request with its registered reply.
func (s *Transport) RoundTrip(r *http.Request) (*http.Response, error) {
	var body []byte
	if r.Body != nil {
		body, _ = io.ReadAll(r.Body)
		_ = r.Body.Close()
	}
	s.mu.Lock()
	s.calls = append(s.calls, Call{Method: r.Method, URL: r.URL.String(), Header: r.Header.Clone(), Body: string(body)})
	reply := s.replies[r.URL.String()]
	s.mu.Unlock()
	if reply == nil {
		return nil, errors.New("unexpected provider request")
	}
	response, err := reply(r)
	if response != nil {
		response.Request = r
	}
	return response, err
}

// JSON is a 200 application/json answer.
func JSON(value any) *http.Response {
	return Answer(http.StatusOK, "application/json", jsjson.MustStringify(value))
}

// Answer is an answer of the status, content type and body.
func Answer(status int, contentType string, body []byte) *http.Response {
	header := http.Header{}
	if contentType != "" {
		header.Set("Content-Type", contentType)
	}
	return &http.Response{StatusCode: status, Header: header, Body: io.NopCloser(bytes.NewReader(body)), ContentLength: int64(len(body))}
}
