package auth

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Ported from tests/cognito.test.ts on the local PostgreSQL; each test names the TypeScript case it keeps.

const (
	issuer    = "https://cognito-idp.ap-northeast-2.amazonaws.com/ap-northeast-2_TestPool"
	domainURL = "https://milo-test.auth.ap-northeast-2.amazoncognito.com"
	publicURL = "https://milo.example.test"
	client    = "configured-client"
	tokenURL  = domainURL + "/oauth2/token"
	jwksURL   = issuer + "/.well-known/jwks.json"
)

var testNow = time.Date(2026, 11, 3, 0, 0, 0, 0, time.UTC).UnixMilli()

var (
	keysOnce        sync.Once
	keys, wrongKeys *apitest.Keys
)

func testKeys(t *testing.T) {
	keysOnce.Do(func() {
		keys = apitest.NewKeys(t, "test-key")
		wrongKeys = apitest.NewKeys(t, "test-key")
	})
}

// faultyStore fails the next AddToken or Put when told to.
type faultyStore struct {
	*store.Store
	failAddToken atomic.Bool
	failPut      atomic.Bool
}

func (f *faultyStore) AddToken(ctx context.Context, token, userID string, expiresAt *int64) error {
	if f.failAddToken.CompareAndSwap(true, false) {
		return errors.New("session-secret-sentinel")
	}
	return f.Store.AddToken(ctx, token, userID, expiresAt)
}

func (f *faultyStore) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	if f.failPut.CompareAndSwap(true, false) {
		return nil, errors.New("metadata unavailable")
	}
	return f.Store.Put(ctx, kind, value, expected)
}

type harness struct {
	t         *testing.T
	db        *apitest.Database
	store     *faultyStore
	identity  *Identity
	provider  *apitest.Transport
	now       atomic.Int64
	mu        sync.Mutex
	nonce     string
	lastToken string
	claims    *jsjson.Object
	signing   *apitest.Keys
	algorithm string
	options   Options
}

func newHarness(t *testing.T, change ...func(*Options)) *harness {
	testKeys(t)
	db := apitest.NewDatabase(t)
	h := &harness{t: t, db: db, store: &faultyStore{Store: db.Store()}, provider: apitest.NewTransport(),
		claims: jsjson.NewObject(), signing: keys, algorithm: "RS256"}
	h.now.Store(testNow)
	h.provider.Reply(tokenURL, func(*http.Request) (*http.Response, error) {
		h.mu.Lock()
		defer h.mu.Unlock()
		h.lastToken = h.signing.Sign(jsjson.Obj("alg", h.algorithm, "kid", "test-key"), h.payload())
		return apitest.JSON(jsjson.Obj("id_token", h.lastToken, "access_token", "provider-access-token-sentinel",
			"refresh_token", "provider-refresh-token-sentinel", "token_type", "Bearer", "expires_in", 3600)), nil
	})
	h.provider.Reply(jwksURL, func(*http.Request) (*http.Response, error) {
		return apitest.JSON(jsjson.Obj("keys", []any{keys.JWK()})), nil
	})
	h.options = Options{Issuer: issuer, ClientID: client, Domain: domainURL, PublicURL: publicURL, Store: h.store,
		Now: func() int64 { return h.now.Load() }, Transport: h.provider}
	for _, c := range change {
		c(&h.options)
	}
	h.identity = h.with(func(*Options) {})
	return h
}

func (h *harness) with(change func(*Options)) *Identity {
	options := h.options
	change(&options)
	identity, err := New(options)
	if err != nil {
		h.t.Fatal(err)
	}
	return identity
}

// payload is the ID token the stub issues; a claim set to Undefined is left out.
func (h *harness) payload() *jsjson.Object {
	claims := jsjson.Obj("iss", issuer, "aud", client, "sub", "subject-one", "token_use", "id", "nonce", h.nonce,
		"exp", testNow/1000+3600, "iat", testNow/1000, "email", "verified@example.test", "email_verified", true)
	for _, key := range h.claims.Keys() {
		value, _ := h.claims.Get(key)
		claims.Set(key, value)
	}
	return claims
}

func (h *harness) begin(identity ...*Identity) LoginStart {
	h.t.Helper()
	target := h.identity
	if len(identity) > 0 {
		target = identity[0]
	}
	flow, err := target.Begin(context.Background())
	if err != nil {
		h.t.Fatal(err)
	}
	parsed, _ := url.Parse(flow.URL)
	h.mu.Lock()
	h.nonce = parsed.Query().Get("nonce")
	h.mu.Unlock()
	return flow
}

func (h *harness) list(kind store.Kind) []*jsjson.Object {
	h.t.Helper()
	project := Installation
	raws, err := h.store.List(context.Background(), kind, &project)
	if err != nil {
		h.t.Fatal(err)
	}
	var objects []*jsjson.Object
	for _, raw := range raws {
		object, _ := readObject(raw)
		objects = append(objects, object)
	}
	return objects
}

// identityState is every user, membership, session and user revision.
func (h *harness) identityState() string {
	return h.db.Rows("SELECT body FROM documents WHERE kind IN ('users','memberships') ORDER BY kind,id") +
		h.db.Rows("SELECT hash,user_id,expires_at FROM tokens ORDER BY hash") +
		h.db.Rows("SELECT id,revision,body FROM revisions WHERE kind='users' ORDER BY id,revision")
}

func (h *harness) tokens() int {
	return strings.Count(h.db.Rows("SELECT hash FROM tokens"), "hash")
}

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func expectCode(t *testing.T, err error, code domain.Code) {
	t.Helper()
	if codeOf(err) != code {
		t.Fatalf("got %v, want %s", err, code)
	}
}

func authenticate(t *testing.T, h *harness, token string, now int64) json.RawMessage {
	t.Helper()
	user, err := h.store.Authenticate(context.Background(), token, now)
	if err != nil {
		t.Fatal(err)
	}
	return user
}

func flowConsumed(h *harness) any {
	value, _ := h.list("authFlows")[0].Get("consumed")
	return value
}

// stores verifier and nonce encrypted and publishes only the S256 challenge and fixed callback
func TestBeginKeepsVerifierAndNonceSealed(t *testing.T) {
	h := newHarness(t)
	started := h.begin()
	parsed, _ := url.Parse(started.URL)
	flows := h.list("authFlows")
	if len(flows) != 1 {
		t.Fatal("one flow")
	}
	id, _ := flows[0].String("id")
	secret, err := h.store.Secret(context.Background(), Installation, id)
	if err != nil {
		t.Fatal(err)
	}
	if !isOpaque(started.State) || !isOpaque(secret.Token) || secret.Token == started.State || *secret.WebhookSecret == secret.Token {
		t.Fatal("opaque, distinct values")
	}
	if started.ExpiresAt != testNow+600_000 {
		t.Fatal(started.ExpiresAt)
	}
	if consumed, _ := flows[0].Get("consumed"); consumed != false {
		t.Fatal("not consumed")
	}
	if expires, _ := flows[0].Number("expiresAt"); int64(expires) != started.ExpiresAt {
		t.Fatal("flow expiry")
	}
	challenge := sha256.Sum256([]byte(secret.Token))
	want := map[string]string{
		"response_type": "code", "client_id": client, "redirect_uri": publicURL + "/api/auth/callback",
		"scope": "openid email", "state": started.State, "nonce": *secret.WebhookSecret,
		"code_challenge_method": "S256", "code_challenge": base64.RawURLEncoding.EncodeToString(challenge[:]),
	}
	if parsed.Scheme+"://"+parsed.Host+parsed.Path != domainURL+"/oauth2/authorize" {
		t.Fatal(parsed)
	}
	for key, value := range want {
		if parsed.Query().Get(key) != value {
			t.Errorf("%s = %q, want %q", key, parsed.Query().Get(key), value)
		}
	}
	if strings.Contains(started.URL, secret.Token) {
		t.Fatal("verifier leaked")
	}
	ordinary := h.db.Rows("SELECT body FROM documents UNION ALL SELECT body FROM revisions")
	sealed := h.db.Rows("SELECT sealed FROM secrets")
	for _, text := range []string{ordinary, sealed} {
		if strings.Contains(text, secret.Token) || strings.Contains(text, *secret.WebhookSecret) {
			t.Fatal("PKCE values in plain records")
		}
	}
	options := StateCookieOptions()
	if StateCookie != "milo_auth_state" || !options.HTTPOnly || !options.Secure || options.SameSite != "lax" ||
		options.Path != "/api/auth" || *options.MaxAge != 600 {
		t.Fatal("state cookie")
	}
	if len(h.provider.Calls()) != 0 {
		t.Fatal("no provider call to begin")
	}
}

// consumes state before exchange and verifies a real RSA signature through the configured JWKS adapter
func TestCompleteConsumesThenVerifies(t *testing.T) {
	h := newHarness(t)
	started := h.begin()
	var consumedAtExchange any
	var revisionAtExchange float64
	h.provider.Reply(tokenURL, func(*http.Request) (*http.Response, error) {
		flow := h.list("authFlows")[0]
		consumedAtExchange, _ = flow.Get("consumed")
		revisionAtExchange, _ = flow.Number("revision")
		h.lastToken = keys.Sign(jsjson.Obj("alg", "RS256", "kid", "test-key"), h.payload())
		return apitest.JSON(jsjson.Obj("id_token", h.lastToken, "access_token", "provider-access-token-sentinel",
			"refresh_token", "provider-refresh-token-sentinel")), nil
	})
	session, err := h.identity.Complete(context.Background(), "code=&+literal", started.State, started.State)
	if err != nil {
		t.Fatal(err)
	}
	if consumedAtExchange != true || revisionAtExchange != 2 {
		t.Fatal("the flow is consumed before the exchange")
	}
	for key, want := range map[string]any{"projectId": Installation, "name": "verified@example.test", "operator": false, "enabled": true} {
		if got, _ := session.User.Get(key); got != want {
			t.Errorf("user %s = %v", key, got)
		}
	}
	if !isOpaque(session.Token) || session.ExpiresAt != testNow+3_600_000 {
		t.Fatal("session token and expiry")
	}
	if string(authenticate(t, h, session.Token, testNow)) != string(jsjson.MustStringify(session.User)) {
		t.Fatal("the session authenticates its user")
	}
	if authenticate(t, h, session.Token, session.ExpiresAt) != nil {
		t.Fatal("the session ends at its expiry")
	}
	calls := h.provider.Calls(tokenURL)
	if len(calls) != 1 || calls[0].Method != http.MethodPost {
		t.Fatal("one token request")
	}
	if calls[0].Header.Get("Content-Type") != "application/x-www-form-urlencoded" || calls[0].Header.Get("Authorization") != "" {
		t.Fatal("token request headers")
	}
	form, _ := url.ParseQuery(calls[0].Body)
	id, _ := h.list("authFlows")[0].String("id")
	secret, _ := h.store.Secret(context.Background(), Installation, id)
	for key, want := range map[string]string{"grant_type": "authorization_code", "client_id": client, "code": "code=&+literal",
		"redirect_uri": publicURL + "/api/auth/callback", "code_verifier": secret.Token} {
		if form.Get(key) != want {
			t.Errorf("form %s = %q", key, form.Get(key))
		}
	}
	if len(form) != 5 || len(h.provider.Calls(jwksURL)) != 1 {
		t.Fatal("form fields and key set request")
	}
	public := string(jsjson.MustStringify(session.User))
	records := h.db.Rows("SELECT body FROM documents UNION ALL SELECT body FROM revisions")
	for _, value := range []string{h.lastToken, "provider-access-token-sentinel", "provider-refresh-token-sentinel"} {
		if strings.Contains(public, value) || strings.Contains(records, value) {
			t.Fatal("provider tokens never recorded")
		}
	}
	if strings.Contains(records, session.Token) || h.db.Rows("SELECT id FROM documents WHERE kind='memberships'") != "null" {
		t.Fatal("no session in records, no membership")
	}
}

// caps the session at twelve hours even when the verified ID token lasts longer
func TestSessionIsCappedAtTwelveHours(t *testing.T) {
	h := newHarness(t)
	h.claims.Set("exp", testNow/1000+24*3600)
	flow := h.begin()
	session, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	if err != nil || session.ExpiresAt != testNow+12*3_600_000 {
		t.Fatal(session.ExpiresAt, err)
	}
}

// rejects %s before any token exchange or identity write
func TestCallbackRejectsBeforeExchange(t *testing.T) {
	for _, condition := range []string{"missing-cookie", "different-cookie", "malformed-state", "malformed-cookie", "unknown-state", "expired", "empty-code"} {
		t.Run(condition, func(t *testing.T) {
			h := newHarness(t)
			flow := h.begin()
			before := h.identityState()
			if condition == "expired" {
				h.now.Store(flow.ExpiresAt)
			}
			state, cookie, code := flow.State, flow.State, "code"
			switch condition {
			case "unknown-state":
				state, cookie = strings.Repeat("a", 43), strings.Repeat("a", 43)
			case "missing-cookie":
				cookie = ""
			case "different-cookie":
				cookie = strings.Repeat("b", 43)
			case "malformed-state":
				state += "\n"
			case "malformed-cookie":
				cookie += "\n"
			case "empty-code":
				code = ""
			}
			_, err := h.identity.Complete(context.Background(), code, state, cookie)
			expectCode(t, err, domain.Unauthenticated)
			if len(h.provider.Calls()) != 0 || h.identityState() != before || flowConsumed(h) != false {
				t.Fatal("nothing exchanged or written")
			}
		})
	}
}

// admits only one of two concurrent callbacks and rejects later replay without another exchange
func TestConcurrentCallbacksAdmitOne(t *testing.T) {
	h := newHarness(t)
	flow := h.begin()
	var wg sync.WaitGroup
	errs := make([]error, 2)
	for i := range errs {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, errs[i] = h.identity.Complete(context.Background(), "code", flow.State, flow.State)
		}()
	}
	wg.Wait()
	if (errs[0] == nil) == (errs[1] == nil) {
		t.Fatalf("exactly one admitted: %v", errs)
	}
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if len(h.provider.Calls(tokenURL)) != 1 || h.tokens() != 1 {
		t.Fatal("one exchange, one session")
	}
}

// rejects %s with zero user/session changes
func TestVerifiedIdentityCannotSupplyAuthority(t *testing.T) {
	cases := []struct {
		name    string
		key     string
		invalid any
	}{
		{"issuer", "iss", issuer + "-other"},
		{"audience", "aud", "other-client"},
		{"access-token purpose", "token_use", "access"},
		{"nonce", "nonce", strings.Repeat("x", 43)},
		{"expired token", "exp", testNow / 1000},
		{"missing expiration", "exp", jsjson.Undefined{}},
		{"missing subject", "sub", jsjson.Undefined{}},
		{"empty subject", "sub", ""},
		{"invalid email", "email", "not-an-email"},
		{"missing email", "email", jsjson.Undefined{}},
		{"unverified email", "email_verified", false},
		{"missing email verification", "email_verified", jsjson.Undefined{}},
		{"string email verification", "email_verified", "true"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			h := newHarness(t)
			flow := h.begin()
			before := h.identityState()
			h.claims.Set(c.key, c.invalid)
			_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
			expectCode(t, err, domain.Unauthenticated)
			if len(h.provider.Calls(tokenURL)) != 1 || h.identityState() != before || flowConsumed(h) != true {
				t.Fatal("one exchange, no identity written, the flow consumed")
			}
		})
	}
}

// rejects a token with %s
func TestRejectsWrongSignatureOrAlgorithm(t *testing.T) {
	for _, condition := range []string{"wrong signature", "wrong algorithm"} {
		t.Run(condition, func(t *testing.T) {
			h := newHarness(t)
			flow := h.begin()
			if condition == "wrong signature" {
				h.signing = wrongKeys
			} else {
				h.algorithm = "HS256"
			}
			_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
			expectCode(t, err, domain.Unauthenticated)
			if len(h.list("users")) != 0 || h.tokens() != 0 {
				t.Fatal("no user, no session")
			}
		})
	}
}

// checks claims even when a trusted verification adapter is injected
func TestInjectedVerifierStillChecksClaims(t *testing.T) {
	calls := 0
	h := newHarness(t, func(o *Options) {
		o.VerifyIDToken = func(context.Context, string) (any, error) {
			calls++
			return jsjson.Obj("iss", issuer, "aud", client, "sub", "forged", "token_use", "id", "nonce", "bad",
				"exp", float64(testNow)/1000+100, "email", "verified@example.test", "email_verified", true, "operator", true), nil
		}
	})
	flow := h.begin()
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if calls != 1 || len(h.list("users")) != 0 || h.tokens() != 0 {
		t.Fatal("verified once, nothing written")
	}
}

func complete(t *testing.T, h *harness, identity *Identity, code string) Session {
	t.Helper()
	flow := h.begin(identity)
	session, err := identity.Complete(context.Background(), code, flow.State, flow.State)
	if err != nil {
		t.Fatal(err)
	}
	return session
}

func putUser(t *testing.T, h *harness, user *jsjson.Object) *jsjson.Object {
	t.Helper()
	var stored *jsjson.Object
	revision, _ := user.Number("revision")
	if err := h.store.Atomic(context.Background(), func(ctx context.Context) (err error) {
		stored, err = put(ctx, h.store, "users", user, int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	return stored
}

// does not merge equal emails, trust group claims, or create project memberships
func TestClaimsGrantNoAuthority(t *testing.T) {
	h := newHarness(t)
	a := complete(t, h, h.identity, "code-a")
	aID, _ := a.User.String("id")
	if err := h.store.Atomic(context.Background(), func(ctx context.Context) error {
		_, err := h.store.Put(ctx, "memberships", jsjson.MustStringify(jsjson.Obj("id", "existing-membership",
			"projectId", "existing-project", "userId", aID, "role", "admin", "revision", 0, "createdAt", testNow, "updatedAt", testNow)), 0)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	memberships := h.db.Rows("SELECT body FROM documents WHERE kind='memberships'")
	for key, value := range map[string]any{"sub": "subject-two", "cognito:groups": []any{"admin"}, "operator": true, "role": "admin", "userId": aID, "projectId": "existing-project"} {
		h.claims.Set(key, value)
	}
	b := complete(t, h, h.identity, "code-b")
	bID, _ := b.User.String("id")
	if operator, _ := b.User.Get("operator"); bID == aID || operator != false {
		t.Fatal("a distinct person without authority")
	}
	if project, _ := b.User.String("projectId"); project != Installation || len(h.list("users")) != 2 {
		t.Fatal("installation users")
	}
	if h.db.Rows("SELECT body FROM documents WHERE kind='memberships'") != memberships {
		t.Fatal("memberships unchanged")
	}
	h.claims.Set("sub", "subject-one")
	again := complete(t, h, h.identity, "code-c")
	if id, _ := again.User.String("id"); id != aID {
		t.Fatal("same subject, same user")
	}
}

// uses only the current server subject allowlist for operator status and preserves other user data
func TestOperatorFromCurrentAllowlistOnly(t *testing.T) {
	h := newHarness(t, func(o *Options) { o.OperatorSubjects = []string{"subject-one"} })
	session := complete(t, h, h.identity, "code")
	if operator, _ := session.User.Get("operator"); operator != true {
		t.Fatal("operator by the allowlist")
	}
	saved := putUser(t, h, session.User.Clone().Set("name", "Local display name"))
	current := h.with(func(o *Options) { o.OperatorSubjects = nil })
	h.claims.Set("cognito:groups", []any{"admin"})
	next := complete(t, h, current, "new-code")
	for _, key := range []string{"id", "name", "createdAt"} {
		want, _ := saved.Get(key)
		if got, _ := next.User.Get(key); got != want {
			t.Errorf("%s kept", key)
		}
	}
	if operator, _ := next.User.Get("operator"); operator != false {
		t.Fatal("operator status follows the current allowlist")
	}
	if enabled, _ := next.User.Get("enabled"); enabled != true {
		t.Fatal("enabled")
	}
	// The stored update keeps the record's own order and changes only operator and updatedAt.
	want := saved.Clone().Set("operator", false).Set("updatedAt", testNow).Set("revision", 3)
	if string(jsjson.MustStringify(next.User)) != string(jsjson.MustStringify(want)) {
		t.Fatalf("updated user %s", jsjson.MustStringify(next.User))
	}
}

// keeps an existing disabled subject disabled and creates no session
func TestDisabledSubjectStaysOut(t *testing.T) {
	h := newHarness(t, func(o *Options) { o.OperatorSubjects = []string{"subject-one"} })
	user := complete(t, h, h.identity, "code").User
	putUser(t, h, user.Clone().Set("enabled", false))
	before := h.identityState()
	flow := h.begin()
	_, err := h.identity.Complete(context.Background(), "another-code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if h.identityState() != before {
		t.Fatal("unchanged")
	}
}

// preserves an existing operator and its sessions when a later email claim is unverified
func TestUnverifiedEmailChangesNothing(t *testing.T) {
	h := newHarness(t, func(o *Options) { o.OperatorSubjects = []string{"subject-one"} })
	complete(t, h, h.identity, "first-code")
	before := h.identityState()
	target := h.with(func(o *Options) { o.OperatorSubjects = nil })
	flow := h.begin(target)
	h.claims.Set("email_verified", false)
	_, err := target.Complete(context.Background(), "second-code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if h.identityState() != before {
		t.Fatal("unchanged")
	}
}

// keeps subjects from different verified issuers distinct even when subject and email match
func TestIssuersKeepSubjectsApart(t *testing.T) {
	h := newHarness(t)
	initial := complete(t, h, h.identity, "first-code")
	second := issuer + "Second"
	secondDomain := "https://second.auth.ap-northeast-2.amazoncognito.com"
	other := apitest.NewTransport()
	var nonce string
	other.Reply(secondDomain+"/oauth2/token", func(*http.Request) (*http.Response, error) {
		claims := h.payload().Set("iss", second).Set("nonce", nonce)
		return apitest.JSON(jsjson.Obj("id_token", keys.Sign(jsjson.Obj("alg", "RS256", "kid", "test-key"), claims))), nil
	})
	other.Reply(second+"/.well-known/jwks.json", func(*http.Request) (*http.Response, error) {
		return apitest.JSON(jsjson.Obj("keys", []any{keys.JWK()})), nil
	})
	target := h.with(func(o *Options) {
		o.Issuer, o.Domain, o.Transport = second, secondDomain, other
		o.Now = func() int64 { return testNow }
	})
	flow, err := target.Begin(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	parsed, _ := url.Parse(flow.URL)
	nonce = parsed.Query().Get("nonce")
	result, err := target.Complete(context.Background(), "second-code", flow.State, flow.State)
	if err != nil {
		t.Fatal(err)
	}
	a, _ := initial.User.String("id")
	b, _ := result.User.String("id")
	an, _ := initial.User.String("name")
	bn, _ := result.User.String("name")
	if a == b || an != bn || len(h.list("users")) != 2 {
		t.Fatal("distinct users of the same name")
	}
}

type closeRecorder struct {
	io.Reader
	closed *atomic.Bool
}

func (c closeRecorder) Close() error {
	c.closed.Store(true)
	return nil
}

// contains %s and never retries the consumed code
func TestProviderFailuresKeepTheFlowConsumed(t *testing.T) {
	for _, condition := range []string{"network", "redirect", "provider failure", "malformed JSON", "missing ID token", "declared overflow", "streamed overflow"} {
		t.Run(condition, func(t *testing.T) {
			h := newHarness(t)
			flow := h.begin()
			before := h.identityState()
			var cancelled atomic.Bool
			h.provider.Reply("https://other.example.test", func(*http.Request) (*http.Response, error) {
				return apitest.JSON(jsjson.Obj("id_token", "x")), nil
			})
			h.provider.Reply(tokenURL, func(*http.Request) (*http.Response, error) {
				switch condition {
				case "network":
					return nil, errors.New("network failure with provider-access-token-sentinel")
				case "redirect":
					response := apitest.Answer(http.StatusFound, "", nil)
					response.Header.Set("Location", "https://other.example.test")
					return response, nil
				case "provider failure":
					response := apitest.JSON(jsjson.Obj("error", "provider-access-token-sentinel"))
					response.StatusCode = 503
					return response, nil
				case "malformed JSON":
					return apitest.Answer(200, "application/json", []byte("provider-access-token-sentinel")), nil
				case "missing ID token":
					return apitest.JSON(jsjson.Obj("access_token", "provider-access-token-sentinel")), nil
				case "declared overflow":
					response := apitest.Answer(200, "application/json", []byte("{}"))
					response.Header.Set("Content-Length", "131072")
					response.ContentLength = 131072
					return response, nil
				}
				response := apitest.Answer(200, "application/json", nil)
				response.Body = closeRecorder{strings.NewReader(strings.Repeat("\x00", 128*1024)), &cancelled}
				response.ContentLength = -1
				return response, nil
			})
			_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
			expectCode(t, err, domain.ProviderUnavailable)
			if strings.Contains(err.Error(), "provider-access-token-sentinel") {
				t.Fatal("no provider text")
			}
			if h.identityState() != before || flowConsumed(h) != true {
				t.Fatal("nothing written, the flow consumed")
			}
			_, err = h.identity.Complete(context.Background(), "code", flow.State, flow.State)
			expectCode(t, err, domain.Unauthenticated)
			if len(h.provider.Calls(tokenURL)) != 1 {
				t.Fatal("never retried")
			}
			if condition == "streamed overflow" && !cancelled.Load() {
				t.Fatal("the overflowing body is closed")
			}
		})
	}
}

// maps an invalid code response to a fixed authentication error
func TestInvalidCodeIsUnauthenticated(t *testing.T) {
	h := newHarness(t)
	flow := h.begin()
	h.provider.Reply(tokenURL, func(*http.Request) (*http.Response, error) {
		response := apitest.JSON(jsjson.Obj("error", "invalid_grant", "error_description", "secret-token-sentinel"))
		response.StatusCode = 400
		return response, nil
	})
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if strings.Contains(err.Error(), "secret-token-sentinel") || len(h.list("users")) != 0 {
		t.Fatal("fixed failure, no user")
	}
}

// writes no identity when verification throws after exchange
func TestVerificationFailureWritesNothing(t *testing.T) {
	h := newHarness(t, func(o *Options) {
		o.VerifyIDToken = func(context.Context, string) (any, error) {
			return nil, errors.New("provider-access-token-sentinel")
		}
	})
	flow := h.begin()
	before := h.identityState()
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if strings.Contains(err.Error(), "provider-access-token-sentinel") || h.identityState() != before || len(h.provider.Calls(tokenURL)) != 1 {
		t.Fatal("nothing written")
	}
}

// rechecks expiration after JWKS retrieval before creating a user or session
func TestExpiryIsCheckedAgainAfterTheKeySet(t *testing.T) {
	h := newHarness(t)
	flow := h.begin()
	before := h.identityState()
	h.claims.Set("exp", float64(testNow)/1000+1)
	h.provider.Reply(jwksURL, func(*http.Request) (*http.Response, error) {
		h.now.Add(2000)
		return apitest.JSON(jsjson.Obj("keys", []any{keys.JWK()})), nil
	})
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.Unauthenticated)
	if h.identityState() != before {
		t.Fatal("nothing written")
	}
}

// rolls back a new user if storing its session fails after token verification
func TestSessionFailureRollsTheUserBack(t *testing.T) {
	h := newHarness(t)
	flow := h.begin()
	before := h.identityState()
	h.store.failAddToken.Store(true)
	_, err := h.identity.Complete(context.Background(), "code", flow.State, flow.State)
	expectCode(t, err, domain.InternalError)
	if strings.Contains(err.Error(), "session-secret-sentinel") || h.identityState() != before || flowConsumed(h) != true {
		t.Fatal("rolled back, the flow consumed")
	}
}

// rolls back an existing operator change if session storage fails
func TestSessionFailureRollsTheOperatorChangeBack(t *testing.T) {
	h := newHarness(t, func(o *Options) { o.OperatorSubjects = []string{"subject-one"} })
	complete(t, h, h.identity, "first-code")
	target := h.with(func(o *Options) { o.OperatorSubjects = nil })
	flow := h.begin(target)
	before := h.identityState()
	h.store.failAddToken.Store(true)
	_, err := target.Complete(context.Background(), "second-code", flow.State, flow.State)
	expectCode(t, err, domain.InternalError)
	if h.identityState() != before {
		t.Fatal("rolled back")
	}
}

// rolls back private PKCE data when saving the flow metadata fails
func TestFlowFailureRollsTheSecretBack(t *testing.T) {
	h := newHarness(t)
	h.store.failPut.Store(true)
	_, err := h.identity.Begin(context.Background())
	expectCode(t, err, domain.InternalError)
	if len(h.list("authFlows")) != 0 || h.db.Rows("SELECT id FROM secrets") != "null" || len(h.provider.Calls()) != 0 {
		t.Fatal("nothing kept")
	}
}

func TestConfigurationIsRefusedNotReady(t *testing.T) {
	h := newHarness(t)
	for name, change := range map[string]func(*Options){
		"http issuer":       func(o *Options) { o.Issuer = "http://cognito.example.test/pool" },
		"issuer root":       func(o *Options) { o.Issuer = "https://cognito.example.test/" },
		"domain path":       func(o *Options) { o.Domain = domainURL + "/path" },
		"public query":      func(o *Options) { o.PublicURL = publicURL + "/?x=1" },
		"credentials":       func(o *Options) { o.Domain = "https://user:pass@d.example.test" },
		"empty client":      func(o *Options) { o.ClientID = "" },
		"long subject":      func(o *Options) { o.OperatorSubjects = []string{strings.Repeat("s", 201)} },
		"same agent client": func(o *Options) { o.Agent = &Agent{ClientID: client, Subject: "s"} },
	} {
		options := h.options
		change(&options)
		if _, err := New(options); codeOf(err) != domain.NotReady {
			t.Errorf("%s: %v", name, err)
		}
	}
}
