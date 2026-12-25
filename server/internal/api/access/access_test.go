package access

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"net/http"
	"net/url"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// Ported from tests/installation-agent.test.ts (the agent's token, its browser login and its allowlist on the
// routes Go serves; a route Go does not serve stands for every other route, which the allowlist refuses alike) and
// from the TypeScript application's request guards and authentication routes, on the local DynamoDB.

const (
	issuer        = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_AgentPool"
	otherIssuer   = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_OtherPool"
	domainURL     = "https://milo-agent.auth.ap-northeast-1.amazoncognito.com"
	publicURL     = "https://milo.example.test"
	browserClient = "browser-client"
	agentClient   = "agent-client"
	agentSubject  = "agent-subject"
	webOrigin     = "http://127.0.0.1:4312"
	adminToken    = "test-admin-token"
)

var (
	agentID  = auth.Hash(jsjson.Obj("issuer", issuer, "sub", agentSubject))
	keysOnce sync.Once
	keys     *apitest.Keys
	other    *apitest.Keys
)

func seconds() int64 { return time.Now().Unix() }

func agentClaims() *jsjson.Object {
	return jsjson.Obj("iss", issuer, "aud", agentClient, "sub", agentSubject, "token_use", "id", "auth_time", seconds(),
		"iat", seconds(), "exp", seconds()+900, "cognito:username", "installation-agent@milo.invalid",
		"email", "installation-agent@milo.invalid", "email_verified", true)
}

func agentToken(change func(*jsjson.Object), key ...*apitest.Keys) string {
	claims := agentClaims()
	if change != nil {
		change(claims)
	}
	signer := keys
	if len(key) > 0 {
		signer = key[0]
	}
	return signer.Sign(jsjson.Obj("alg", "RS256", "kid", "test-key"), claims)
}

type fixture struct {
	t        *testing.T
	db       *apitest.Database
	store    *store.Store
	app      *httpapp.App
	provider *apitest.Transport
	// frozen, when not zero, is the time in milliseconds both the application and the identity provider read;
	// the system clock otherwise.
	frozen atomic.Int64
	login  struct {
		mu     sync.Mutex
		nonce  string
		claims *jsjson.Object
	}
}

type setup struct {
	cognito bool
	agent   bool
}

func newFixture(t *testing.T, s setup) *fixture {
	keysOnce.Do(func() {
		keys = apitest.NewKeys(t, "test-key")
		other = apitest.NewKeys(t, "test-key")
	})
	db := apitest.NewDatabase(t)
	f := &fixture{t: t, db: db, store: db.Store(), provider: apitest.NewTransport()}
	now := time.Now().UnixMilli()
	if err := f.store.Atomic(context.Background(), func(ctx context.Context) error {
		if _, err := f.store.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", "admin", "projectId", "installation",
			"revision", 0, "createdAt", now, "updatedAt", now, "name", "Test operator", "operator", true, "enabled", true)), 0); err != nil {
			return err
		}
		return f.store.AddToken(ctx, adminToken, "admin", nil)
	}); err != nil {
		t.Fatal(err)
	}
	f.provider.Reply(issuer+"/.well-known/jwks.json", func(*http.Request) (*http.Response, error) {
		return apitest.JSON(jsjson.Obj("keys", []any{keys.JWK()})), nil
	})
	f.provider.Reply(domainURL+"/oauth2/token", func(*http.Request) (*http.Response, error) {
		f.login.mu.Lock()
		defer f.login.mu.Unlock()
		claims := jsjson.Obj("iss", issuer, "aud", browserClient, "token_use", "id", "nonce", f.login.nonce,
			"exp", f.now()/1000+3600, "email_verified", true)
		for _, key := range f.login.claims.Keys() {
			value, _ := f.login.claims.Get(key)
			claims.Set(key, value)
		}
		return apitest.JSON(jsjson.Obj("id_token", keys.Sign(jsjson.Obj("alg", "RS256", "kid", "test-key"), claims))), nil
	})
	options := Options{Store: f.store, Now: f.now}
	if s.cognito {
		identityOptions := auth.Options{Issuer: issuer, ClientID: browserClient, Domain: domainURL, PublicURL: publicURL,
			Store: f.store, Transport: f.provider, Now: f.now}
		if s.agent {
			identityOptions.Agent = &auth.Agent{ClientID: agentClient, Subject: agentSubject}
		}
		identity, err := auth.New(identityOptions)
		if err != nil {
			t.Fatal(err)
		}
		options.Identity = identity
	}
	f.app, _ = NewApp(httpapp.Options{WebOrigins: []string{webOrigin}}, options)
	return f
}

// now is the fixture's clock in milliseconds: the frozen time when set, the system clock otherwise.
func (f *fixture) now() int64 {
	if frozen := f.frozen.Load(); frozen != 0 {
		return frozen
	}
	return time.Now().UnixMilli()
}

func (f *fixture) inject(method, target string, header map[string]string, body string) httpapp.Result {
	f.t.Helper()
	copied := map[string]string{}
	for k, v := range header {
		copied[k] = v
	}
	header = copied
	if body != "" {
		header["content-length"] = jsjson.FormatNumber(float64(len(body)))
	}
	return f.app.Serve(context.Background(), &httpapp.Request{Method: method, URL: target, Header: header, Body: []byte(body)})
}

// agent sends a request as the installation skill does: the agent's ID token in its own header and nothing else.
func (f *fixture) agent(path, method string, payload any, token string, extra map[string]string) httpapp.Result {
	header := map[string]string{"x-milo-agent-token": token}
	body := ""
	if payload != nil {
		header["content-type"] = "application/json"
		body = string(jsjson.MustStringify(payload))
	}
	for k, v := range extra {
		header[k] = v
	}
	return f.inject(method, "/api"+path, header, body)
}

func object(t *testing.T, body []byte) *jsjson.Object {
	t.Helper()
	value, err := jsjson.ParseBytes(body)
	o, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		t.Fatalf("not an object: %s", body)
	}
	return o
}

func userOf(t *testing.T, result httpapp.Result) *jsjson.Object {
	t.Helper()
	user, ok := object(t, result.Body).Object("user")
	if !ok {
		t.Fatalf("no user: %s", result.Body)
	}
	return user
}

var project = jsjson.Obj("name", "Agent project", "provider", "github", "origin", "https://api.github.com",
	"repository", "team/agent", "branch", "main", "token", "agent-source-secret", "checks", []any{}, "requiredCi", []any{"build"})

// resolves the agent token to the agent, an installation operator, without creating a session
func TestAgentTokenResolvesTheAgent(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	sessions := storetest.Text(f.db.State().Tokens)
	response := f.agent("/session", "GET", nil, agentToken(nil), nil)
	if response.Status != 200 || len(response.Cookies) != 0 {
		t.Fatal(response.Status, string(response.Body))
	}
	user := userOf(t, response)
	for key, want := range map[string]any{"id": agentID, "projectId": "installation", "name": auth.AgentName, "operator": true, "enabled": true, "agent": true} {
		if got, _ := user.Get(key); got != want {
			t.Errorf("%s = %v", key, got)
		}
	}
	if storetest.Text(f.db.State().Tokens) != sessions {
		t.Fatal("no session")
	}
	if id, _ := userOf(t, f.agent("/session", "GET", nil, agentToken(nil), nil)).String("id"); id != agentID {
		t.Fatal("the same user again")
	}
	agents := slices.DeleteFunc(storetest.Of(f.db.State().Documents, "users"), func(user storetest.Document) bool {
		return !strings.Contains(user.Body, `"agent":true`)
	})
	if len(agents) != 1 || agents[0].ID != agentID {
		t.Fatalf("agent users = %+v", agents)
	}
}

func hmacToken() string {
	input := apitest.Segment(jsjson.Obj("alg", "HS256", "kid", "test-key")) + "." + apitest.Segment(agentClaims())
	mac := hmac.New(sha256.New, []byte("shared"))
	mac.Write([]byte(input))
	return input + "." + base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
}

// refuses a token %s and changes nothing
func TestRefusedAgentTokensChangeNothing(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	cases := map[string]func() string{
		"signed with another key":                func() string { return agentToken(nil, other) },
		"issued by another user pool":            func() string { return agentToken(func(c *jsjson.Object) { c.Set("iss", otherIssuer) }) },
		"issued to the browser client":           func() string { return agentToken(func(c *jsjson.Object) { c.Set("aud", browserClient) }) },
		"issued by the agent client to a person": func() string { return agentToken(func(c *jsjson.Object) { c.Set("sub", "person-subject") }) },
		"an access token":                        func() string { return agentToken(func(c *jsjson.Object) { c.Set("token_use", "access") }) },
		"expired":                                func() string { return agentToken(func(c *jsjson.Object) { c.Set("exp", seconds()-1) }) },
		"without an expiry":                      func() string { return agentToken(func(c *jsjson.Object) { c.Delete("exp") }) },
		"unsigned": func() string {
			return apitest.Segment(jsjson.Obj("alg", "none")) + "." + apitest.Segment(agentClaims()) + "."
		},
		"signed with a shared key": hmacToken,
		"malformed":                func() string { return "not-a-token" },
		"empty":                    func() string { return "" },
	}
	for name, token := range cases {
		before := f.db.Everything()
		response := f.agent("/projects", "POST", project, token(), nil)
		if response.Status != 401 || len(response.Cookies) != 0 || f.db.Everything() != before {
			t.Errorf("%s: %d %s", name, response.Status, response.Body)
		}
	}
}

// refuses an agent token sent with another credential, and every agent token without an agent
func TestAgentTokenWithAnotherCredential(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	before := f.db.Everything()
	for _, extra := range []map[string]string{{"authorization": "Bearer " + adminToken}, {"cookie": "milo_session=opaque"}} {
		if status := f.agent("/projects", "POST", project, agentToken(nil), extra).Status; status != 401 {
			t.Fatal(extra, status)
		}
		if status := f.agent("/session", "GET", nil, agentToken(nil), extra).Status; status != 401 {
			t.Fatal(extra, status)
		}
	}
	if f.db.Everything() != before {
		t.Fatal("unchanged")
	}
	for _, s := range []setup{{cognito: true}, {}} {
		none := newFixture(t, s)
		nothing := none.db.Everything()
		if none.agent("/session", "GET", nil, agentToken(nil), nil).Status != 401 || none.db.Everything() != nothing {
			t.Fatal("no agent, no agent request")
		}
	}
}

// refuses a disabled agent from its next request and leaves its state as it was
func TestDisabledAgentIsRefused(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	user := userOf(t, f.agent("/session", "GET", nil, agentToken(nil), nil))
	revision, _ := user.Number("revision")
	if err := f.store.Atomic(context.Background(), func(ctx context.Context) error {
		_, err := f.store.Put(ctx, "users", jsjson.MustStringify(user.Clone().Set("enabled", false)), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	before := f.db.Everything()
	for _, request := range [][2]string{{"GET", "/session"}, {"PUT", "/projects/p/factory-draft"}, {"POST", "/projects"}} {
		if status := f.agent(request[1], request[0], jsjson.Obj("revision", 0), agentToken(nil), nil).Status; status != 401 {
			t.Fatal(request, status)
		}
	}
	if f.db.Everything() != before {
		t.Fatal("unchanged")
	}
}

func (f *fixture) signIn(claims *jsjson.Object) httpapp.Result {
	f.t.Helper()
	started := f.inject("GET", "/api/auth/login", nil, "")
	location, _ := started.Header("location")
	if started.Status != 302 {
		f.t.Fatal(started.Status)
	}
	parsed, _ := url.Parse(location)
	state := parsed.Query().Get("state")
	f.login.mu.Lock()
	f.login.nonce, f.login.claims = parsed.Query().Get("nonce"), claims
	f.login.mu.Unlock()
	return f.inject("GET", "/api/auth/callback?code=code&state="+state, map[string]string{"cookie": "milo_auth_state=" + state}, "")
}

func sessionCookie(result httpapp.Result) bool {
	for _, cookie := range result.Cookies {
		if strings.HasPrefix(cookie, "milo_session=") && !strings.HasPrefix(cookie, "milo_session=;") {
			return true
		}
	}
	return false
}

// creates no Milo session for the agent, while a person still signs in as before
func TestAgentBrowserLoginMakesNoSession(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	tokens := storetest.Text(f.db.State().Tokens)
	agent := f.signIn(jsjson.Obj("sub", agentSubject, "email", "installation-agent@milo.invalid"))
	if agent.Status != 401 || sessionCookie(agent) || storetest.Text(f.db.State().Tokens) != tokens {
		t.Fatal(agent.Status)
	}
	if raw, _ := f.store.Get(context.Background(), "users", agentID); raw != nil {
		t.Fatal("no agent user")
	}
	person := f.signIn(jsjson.Obj("sub", "person-subject", "email", "person@example.test"))
	if person.Status != 302 || !sessionCookie(person) {
		t.Fatal(person.Status)
	}
	raw, _ := f.store.Get(context.Background(), "users", auth.Hash(jsjson.Obj("issuer", issuer, "sub", "person-subject")))
	recorded := object(t, raw)
	if name, _ := recorded.String("name"); name != "person@example.test" {
		t.Fatal(name)
	}
	if operator, _ := recorded.Get("operator"); operator != false {
		t.Fatal("not an operator")
	}
	if f.agent("/session", "GET", nil, agentToken(nil), nil).Status != 200 {
		t.Fatal("the agent request")
	}
	again := f.signIn(jsjson.Obj("sub", agentSubject, "email", "installation-agent@milo.invalid"))
	if again.Status != 401 || sessionCookie(again) {
		t.Fatal("a recorded agent never becomes a browser session")
	}
}

// refuses settings and work the allowlist does not name (of the routes Go serves, and any other route)
func TestAgentAllowlist(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	if f.agent("/session", "GET", nil, agentToken(nil), nil).Status != 200 {
		t.Fatal("the agent's user")
	}
	before := f.db.Everything()
	for _, refused := range [][2]string{{"GET", "/settings"}, {"POST", "/unknown"}, {"DELETE", "/session"},
		{"POST", "/session"}, {"GET", "/auth/config"}, {"GET", "/auth/login"}, {"GET", "/projects/p/dashboard"}} {
		var payload any
		if refused[0] != "GET" {
			payload = jsjson.NewObject()
		}
		if status := f.agent(refused[1], refused[0], payload, agentToken(nil), nil).Status; status != 403 {
			t.Errorf("%v: %d", refused, status)
		}
	}
	if f.db.Everything() != before {
		t.Fatal("unchanged")
	}
	users := f.agent("/users", "GET", nil, agentToken(nil), nil)
	if users.Status != 200 || !strings.Contains(string(users.Body), agentID) {
		t.Fatal("the agent reads the users")
	}
	if f.agent("/session", "HEAD", nil, agentToken(nil), nil).Status != 200 {
		t.Fatal("a HEAD of an allowed read")
	}
}

// A write the allowlist names runs its check first; a check that refuses answers forbidden before the route.
func TestAgentWriteChecks(t *testing.T) {
	f := newFixture(t, setup{cognito: true, agent: true})
	a := New(Options{Store: f.store, Identity: nil})
	app := httpapp.New(httpapp.Options{})
	ran := 0
	app.Handle("POST", "/api/projects/:projectId/runs", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		ran++
		return jsjson.Obj("projectId", r.Param("projectId")), nil
	})
	identity, _ := auth.New(auth.Options{Issuer: issuer, ClientID: browserClient, Domain: domainURL, PublicURL: publicURL,
		Store: f.store, Transport: f.provider, Agent: &auth.Agent{ClientID: agentClient, Subject: agentSubject}})
	a.options.Identity = identity
	a.Allow("POST", "/api/projects/:projectId/runs", func(r *httpapp.Request, _ *jsjson.Object) (bool, error) {
		body, err := r.JSONBody()
		input, _ := body.(*jsjson.Object)
		kind, _ := input.String("kind")
		return kind == "baseline", err
	})
	app.SetPreHandler(a.AgentScope)
	serve := func(kind string) httpapp.Result {
		body := string(jsjson.MustStringify(jsjson.Obj("kind", kind)))
		return app.Serve(context.Background(), &httpapp.Request{Method: "POST", URL: "/api/projects/p%20q/runs",
			Header: map[string]string{"x-milo-agent-token": agentToken(nil), "content-type": "application/json", "content-length": "20"}, Body: []byte(body)})
	}
	if refused := serve("ontology"); refused.Status != 403 || ran != 0 {
		t.Fatal(refused.Status)
	}
	if admitted := serve("baseline"); admitted.Status != 200 || ran != 1 || string(admitted.Body) != `{"projectId":"p q"}` {
		t.Fatal(admitted.Status, string(admitted.Body))
	}
}
