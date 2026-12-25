// Package apitest gives the API's tests a canonical store of their own on the local DynamoDB and a stub
// identity provider, as the store's tests and the TypeScript tests use them. It is imported by tests only.
package apitest

import (
	"bytes"
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"io"
	"math/big"
	"net/http"
	"path/filepath"
	"runtime"
	"sync"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// Key is the data key of the test stores.
const Key = "1111111111111111111111111111111111111111111111111111111111111111"

// Root is the repository root.
func Root() string {
	_, file, _, _ := runtime.Caller(0)
	return filepath.Join(filepath.Dir(file), "..", "..", "..", "..")
}

// Database is one test's canonical table on the local DynamoDB (see storetest).
type Database struct {
	*storetest.Table
	t testing.TB
}

// NewDatabase creates a table of the test's own.
func NewDatabase(t testing.TB) *Database {
	t.Helper()
	return &Database{Table: storetest.New(t), t: t}
}

func (d *Database) open(records store.Records) *store.Store {
	d.t.Helper()
	s, err := store.New(store.Options{EncryptionKey: Key, Table: d.Name, Client: d.Client, Records: records})
	if err != nil {
		d.t.Fatal(err)
	}
	d.t.Cleanup(s.Close)
	return s
}

// Store opens a canonical store on the test's table that reads and writes records through the record contract, as
// an installation's store does.
func (d *Database) Store() *store.Store {
	d.t.Helper()
	return d.open(cstore.Records)
}

// Recorded opens a canonical store on the test's table without the record contract: it writes a recorded state's
// records as that state holds them, conforming or not, and reads them back as the table holds them, members this
// release does not know included.
func (d *Database) Recorded() *store.Store {
	d.t.Helper()
	return d.open(nil)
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
