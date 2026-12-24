package access

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The request guards and the local session routes, with the answers the TypeScript application gives (status,
// headers and body bytes).

func failureBody(code domain.Code) string {
	return `{"error":{"code":"` + string(code) + `","message":"` + code.Message() + `"}}`
}

func expectAnswer(t *testing.T, name string, result httpapp.Result, status int, body string) {
	t.Helper()
	if result.Status != status || (body != "" && string(result.Body) != body) {
		t.Errorf("%s: %d %s, want %d %s", name, result.Status, result.Body, status, body)
	}
	want := map[string]string{
		"x-content-type-options": "nosniff", "referrer-policy": "no-referrer", "cache-control": "no-store",
		"content-security-policy": httpapp.ContentSecurityPolicy,
	}
	for header, value := range want {
		if got, _ := result.Header(header); got != value {
			t.Errorf("%s: %s = %q", name, header, got)
		}
	}
}

func TestHealthAndConfiguration(t *testing.T) {
	local := newFixture(t, setup{})
	expectAnswer(t, "health", local.inject("GET", "/health", nil, ""), 200, `{"ready":true}`)
	expectAnswer(t, "local", local.inject("GET", "/api/auth/config", nil, ""), 200, `{"mode":"local"}`)
	expectAnswer(t, "login without Cognito", local.inject("GET", "/api/auth/login", nil, ""), 409, failureBody(domain.NotReady))
	expectAnswer(t, "callback without Cognito", local.inject("GET", "/api/auth/callback?code=a&code=b", nil, ""), 409, failureBody(domain.NotReady))
	cognito := newFixture(t, setup{cognito: true})
	expectAnswer(t, "cognito", cognito.inject("GET", "/api/auth/config", nil, ""), 200, `{"mode":"cognito"}`)
	expectAnswer(t, "callback without state", cognito.inject("GET", "/api/auth/callback?code=x", nil, ""), 400, failureBody(domain.InvalidInput))
	expectAnswer(t, "repeated code", cognito.inject("GET", "/api/auth/callback?code=a&code=b&state=s", nil, ""), 400, failureBody(domain.InvalidInput))
	head := local.inject("HEAD", "/health", nil, "")
	if contentType, _ := head.Header("content-type"); head.Status != 200 || len(head.Body) != 0 || contentType != "application/json; charset=utf-8" {
		t.Fatal("HEAD answers the GET route without its body")
	}
}

func TestLoginRedirectsWithTheStateCookie(t *testing.T) {
	f := newFixture(t, setup{cognito: true})
	// The clock stands still on a whole second, so the session lasts exactly as long as the ID token's hour
	// however long the requests take.
	f.frozen.Store(time.Now().Truncate(time.Second).UnixMilli())
	started := f.inject("GET", "/api/auth/login", nil, "")
	location, _ := started.Header("location")
	_, typed := started.Header("content-type")
	if started.Status != 302 || !strings.HasPrefix(location, domainURL+"/oauth2/authorize?response_type=code&client_id=browser-client&redirect_uri=https%3A%2F%2Fmilo.example.test%2Fapi%2Fauth%2Fcallback&scope=openid+email&state=") || typed || len(started.Body) != 0 {
		t.Fatal(started.Status, location)
	}
	if len(started.Cookies) != 1 || !strings.HasSuffix(started.Cookies[0], "; Max-Age=600; Path=/api/auth; HttpOnly; Secure; SameSite=Lax") {
		t.Fatal(started.Cookies)
	}
	callback := f.signIn(jsjson.Obj("sub", "person-subject", "email", "person@example.test"))
	location, _ = callback.Header("location")
	if callback.Status != 302 || location != "/" || len(callback.Cookies) != 2 ||
		!strings.HasSuffix(callback.Cookies[0], "; Path=/; HttpOnly; Secure; SameSite=Strict") ||
		callback.Cookies[1] != "milo_auth_state=; Max-Age=0; Path=/api/auth; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax" {
		t.Fatal(callback.Status, callback.Cookies)
	}
	maxAge := strings.Split(strings.Split(callback.Cookies[0], "Max-Age=")[1], ";")[0]
	if maxAge != "3600" {
		t.Fatal(maxAge)
	}
	replay := f.inject("GET", "/api/auth/callback?code=code&state="+strings.Repeat("a", 43), map[string]string{"cookie": "milo_auth_state=" + strings.Repeat("a", 43)}, "")
	expectAnswer(t, "replay", replay, 401, failureBody(domain.Unauthenticated))
	if len(replay.Cookies) != 1 || !strings.HasPrefix(replay.Cookies[0], "milo_auth_state=; Max-Age=0") {
		t.Fatal("the state cookie is cleared on failure too")
	}
	session := f.inject("GET", "/api/session", map[string]string{"cookie": strings.Split(callback.Cookies[0], ";")[0]}, "")
	if name, _ := userOf(t, session).String("name"); name != "person@example.test" {
		t.Fatal("the session cookie authenticates the person")
	}
}

func TestLocalSessionSignIn(t *testing.T) {
	f := newFixture(t, setup{})
	json := map[string]string{"content-type": "application/json"}
	body := `{"token":"` + adminToken + `"}`
	signed := f.inject("POST", "/api/session", json, body)
	expectAnswer(t, "sign-in", signed, 200, "")
	if len(signed.Cookies) != 1 || !strings.HasSuffix(signed.Cookies[0], "; Max-Age=43200; Path=/; HttpOnly; SameSite=Strict") {
		t.Fatal(signed.Cookies)
	}
	user := userOf(t, signed)
	if id, _ := user.String("id"); id != "admin" {
		t.Fatal(id)
	}
	stored, _ := f.store.Get(t.Context(), "users", "admin")
	if string(jsjson.MustStringify(jsjson.Obj("user", stored))) != string(signed.Body) {
		t.Fatal("the stored user as stored")
	}
	cookie := strings.Split(signed.Cookies[0], ";")[0]
	expectAnswer(t, "the new session", f.inject("GET", "/api/session", map[string]string{"cookie": cookie}, ""), 200, string(signed.Body))
	for name, c := range map[string]struct {
		header map[string]string
		body   string
		status int
		code   domain.Code
	}{
		"text":            {map[string]string{"content-type": "text/plain"}, body, 200, ""},
		"charset":         {map[string]string{"content-type": "Application/JSON; charset=utf-8"}, body, 200, ""},
		"octet stream":    {map[string]string{"content-type": "application/octet-stream"}, body, 500, domain.InternalError},
		"no content type": {nil, body, 500, domain.InternalError},
		"empty type":      {map[string]string{"content-type": ""}, body, 500, domain.InternalError},
		"empty JSON":      {json, "", 400, domain.InvalidInput},
		"invalid JSON":    {json, "{bad", 400, domain.InvalidInput},
		"extra key":       {json, `{"token":"x","admin":true}`, 400, domain.InvalidInput},
		"array":           {json, `["x"]`, 400, domain.InvalidInput},
		"long token":      {json, `{"token":"` + strings.Repeat("a", 8193) + `"}`, 400, domain.InvalidInput},
		// The token's length counts UTF-16 code units, as JavaScript's String length does.
		"astral token":      {json, `{"token":"` + strings.Repeat("😀", 4096) + `"}`, 401, domain.Unauthenticated},
		"long astral token": {json, `{"token":"` + strings.Repeat("😀", 4097) + `"}`, 400, domain.InvalidInput},
		"lone surrogate":    {json, `{"token":"\ud800"}`, 401, domain.Unauthenticated},
		"empty token":       {json, `{"token":""}`, 400, domain.InvalidInput},
		"unknown token":     {json, `{"token":"unknown"}`, 401, domain.Unauthenticated},
		"over the limit":    {json, `"` + strings.Repeat("a", httpapp.BodyLimit) + `"`, 500, domain.InternalError},
	} {
		result := f.inject("POST", "/api/session", c.header, c.body)
		want := ""
		if c.code != "" {
			want = failureBody(c.code)
		}
		expectAnswer(t, name, result, c.status, want)
	}
	cognito := newFixture(t, setup{cognito: true})
	expectAnswer(t, "with Cognito", cognito.inject("POST", "/api/session", json, body), 403, failureBody(domain.Forbidden))
}

func TestSessionCredentials(t *testing.T) {
	f := newFixture(t, setup{})
	for name, header := range map[string]map[string]string{
		"bearer":         {"authorization": "Bearer " + adminToken},
		"cookie":         {"cookie": "milo_session=" + adminToken},
		"encoded cookie": {"cookie": "other=1; milo_session=test%2Dadmin-token; milo_session=second"},
	} {
		if result := f.inject("GET", "/api/session", header, ""); result.Status != 200 {
			t.Errorf("%s: %d", name, result.Status)
		}
	}
	for name, header := range map[string]map[string]string{
		"none":           nil,
		"lower bearer":   {"authorization": "bearer " + adminToken},
		"quoted cookie":  {"cookie": `milo_session="` + adminToken + `"`},
		"bearer wins":    {"authorization": "Bearer wrong", "cookie": "milo_session=" + adminToken},
		"another scheme": {"authorization": "Basic " + adminToken, "cookie": "milo_session=nothing"},
	} {
		expectAnswer(t, name, f.inject("GET", "/api/session", header, ""), 401, failureBody(domain.Unauthenticated))
	}
	// An agent user never authenticates with a session token.
	if err := f.store.Atomic(t.Context(), func(ctx contextT) error {
		if _, err := f.store.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", "agent", "projectId", "installation",
			"revision", 0, "createdAt", 1, "updatedAt", 1, "name", "a", "operator", true, "enabled", true, "agent", true)), 0); err != nil {
			return err
		}
		return f.store.AddToken(ctx, "agent-session", "agent", nil)
	}); err != nil {
		t.Fatal(err)
	}
	expectAnswer(t, "agent session", f.inject("GET", "/api/session", map[string]string{"authorization": "Bearer agent-session"}, ""), 401, failureBody(domain.Unauthenticated))
}

func TestSignOutAndUsers(t *testing.T) {
	f := newFixture(t, setup{})
	signed := f.inject("POST", "/api/session", map[string]string{"content-type": "application/json"}, `{"token":"`+adminToken+`"}`)
	cookie := strings.Split(signed.Cookies[0], ";")[0]
	out := f.inject("DELETE", "/api/session", map[string]string{"cookie": cookie, "origin": webOrigin}, "")
	expectAnswer(t, "sign-out", out, 200, `{"ok":true}`)
	if len(out.Cookies) != 1 || out.Cookies[0] != "milo_session=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax" {
		t.Fatal(out.Cookies)
	}
	expectAnswer(t, "revoked", f.inject("GET", "/api/session", map[string]string{"cookie": cookie}, ""), 401, failureBody(domain.Unauthenticated))
	expectAnswer(t, "sign-out without a session", f.inject("DELETE", "/api/session", map[string]string{"content-type": "text/plain"}, "x"), 200, `{"ok":true}`)
	users := f.inject("GET", "/api/users", map[string]string{"authorization": "Bearer " + adminToken}, "")
	stored, _ := f.store.Get(t.Context(), "users", "admin")
	expectAnswer(t, "users", users, 200, `{"users":[`+string(stored)+`]}`)
	if err := f.store.Atomic(t.Context(), func(ctx contextT) error {
		if _, err := f.store.Put(ctx, "users", jsjson.MustStringify(jsjson.Obj("id", "person", "projectId", "installation",
			"revision", 0, "createdAt", 1, "updatedAt", 1, "name", "p", "operator", false, "enabled", true)), 0); err != nil {
			return err
		}
		return f.store.AddToken(ctx, "person-token", "person", nil)
	}); err != nil {
		t.Fatal(err)
	}
	expectAnswer(t, "users for a person", f.inject("GET", "/api/users", map[string]string{"authorization": "Bearer person-token"}, ""), 403, failureBody(domain.Forbidden))
}

func TestOriginAndNotFound(t *testing.T) {
	f := newFixture(t, setup{})
	expectAnswer(t, "forged origin", f.inject("DELETE", "/api/session", map[string]string{"origin": "https://evil.example"}, ""), 403, failureBody(domain.Forbidden))
	expectAnswer(t, "forged origin, oversized", f.inject("POST", "/api/session", map[string]string{"origin": "https://evil.example", "content-type": "application/json"}, strings.Repeat(" ", httpapp.BodyLimit+1)), 403, failureBody(domain.Forbidden))
	expectAnswer(t, "safe method", f.inject("GET", "/api/session", map[string]string{"origin": "https://evil.example", "authorization": "Bearer " + adminToken}, ""), 200, "")
	// The webhook route went with webhooks (requests/intake, 2026-12-08), and with it the Origin rule's exemption.
	expectAnswer(t, "no exemption for hooks", f.inject("POST", "/api/hooks/x", map[string]string{"origin": "https://evil.example"}, ""), 403, failureBody(domain.Forbidden))
	expectAnswer(t, "no hook route", f.inject("POST", "/api/hooks/x", nil, ""), 404,
		`{"message":"Route POST:/api/hooks/x not found","error":"Not Found","statusCode":404}`)
	expectAnswer(t, "unknown", f.inject("GET", "/api/nothing?x=1", nil, ""), 404, `{"message":"Route GET:/api/nothing?x=1 not found","error":"Not Found","statusCode":404}`)
	expectAnswer(t, "another method", f.inject("PUT", "/api/session", nil, ""), 404, `{"message":"Route PUT:/api/session not found","error":"Not Found","statusCode":404}`)
	expectAnswer(t, "trailing slash", f.inject("GET", "/api/session/", nil, ""), 404, "")
	expectAnswer(t, "encoded path", f.inject("GET", "/api/%73ession", map[string]string{"authorization": "Bearer " + adminToken}, ""), 200, "")
	bad := f.inject("GET", "/api/%zz", nil, "")
	if bad.Status != 400 || string(bad.Body) != `{"error":"Bad Request","code":"FST_ERR_BAD_URL","message":"'/api/%zz' is not a valid url component","statusCode":400}` {
		t.Fatal(bad.Status, string(bad.Body))
	}
	console := httpapp.New(httpapp.Options{APINotFound: true})
	expectAnswer(t, "console mode", console.Serve(t.Context(), &httpapp.Request{Method: "GET", URL: "/api/x", Header: map[string]string{}}), 404, failureBody(domain.NotFound))
}

func TestEveryFailureAnswersItsStatus(t *testing.T) {
	app := httpapp.New(httpapp.Options{})
	for _, code := range domain.Codes {
		app.Handle("GET", "/"+string(code), func(*httpapp.Request, *httpapp.Response) (any, error) {
			return nil, domain.NewError(code)
		})
	}
	app.Handle("GET", "/other", func(*httpapp.Request, *httpapp.Response) (any, error) {
		return nil, errOther
	})
	app.Handle("GET", "/panic", func(*httpapp.Request, *httpapp.Response) (any, error) { panic("private") })
	statuses := map[domain.Code]int{"unauthenticated": 401, "forbidden": 403, "not_found": 404, "conflict": 409,
		"invalid_input": 400, "not_ready": 409, "budget_exhausted": 409, "provider_unavailable": 502,
		"provider_denied": 403, "outcome_unknown": 409, "tool_unavailable": 503, "cancelled": 409, "internal_error": 500}
	for _, code := range domain.Codes {
		result := app.Serve(t.Context(), &httpapp.Request{Method: "GET", URL: "/" + string(code), Header: map[string]string{}})
		expectAnswer(t, string(code), result, statuses[code], failureBody(code))
		if contentType, _ := result.Header("content-type"); contentType != "application/json; charset=utf-8" {
			t.Fatal(contentType)
		}
	}
	for _, path := range []string{"/other", "/panic"} {
		expectAnswer(t, path, app.Serve(t.Context(), &httpapp.Request{Method: "GET", URL: path, Header: map[string]string{}}), 500, failureBody(domain.InternalError))
	}
}

type contextT = context.Context

var errOther = errors.New("provider said: AccessDenied")
