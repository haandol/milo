package gateway

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"io"
	"log/slog"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The echo application stands in for the API: it records what reached it and answers the body it got.

func sha(body []byte) string {
	sum := sha256.Sum256(body)
	return hex.EncodeToString(sum[:])
}

type echo struct {
	requests int
	observed *httpapp.Request
	answer   func(r *httpapp.Request) httpapp.Result
}

func (e *echo) Serve(_ context.Context, r *httpapp.Request) httpapp.Result {
	e.requests++
	e.observed = r
	if e.answer != nil {
		return e.answer(r)
	}
	body := r.Body
	if len(body) == 0 {
		body = []byte("empty")
	}
	return httpapp.Result{Status: 200, Headers: []httpapp.Header{{Name: "content-type", Value: "application/octet-stream"},
		{Name: "content-length", Value: "5"}, {Name: "connection", Value: "keep-alive"}}, Body: body}
}

// event is the Function URL event CloudFront's signed call to /echo with the body makes: a request with a body
// states its hash, as a management screen and the installation agent send it.
func event(body []byte, base64Body bool) *jsjson.Object {
	method := "GET"
	headers := jsjson.Obj("host", "abcdefghijklmnopqrstuvwxyz012345.lambda-url.ap-northeast-1.on.aws",
		"authorization", "AWS4-HMAC-SHA256 Credential=ASIA/20261208/ap-northeast-1/lambda/aws4_request, SignedHeaders=host;x-amz-date, Signature=0",
		"x-amz-date", "20261208T000000Z", "x-amz-security-token", "cloudfront-session")
	if len(body) > 0 {
		method = "POST"
		contentType := "text/plain"
		if base64Body {
			contentType = "application/octet-stream"
		}
		headers.Set("content-type", contentType).Set("x-amz-content-sha256", sha(body))
	}
	text := string(body)
	if base64Body {
		text = base64.StdEncoding.EncodeToString(body)
	}
	return jsjson.Obj("version", "2.0", "routeKey", "$default", "rawPath", "/echo", "rawQueryString", "",
		"headers", headers, "body", text, "isBase64Encoded", base64Body,
		"requestContext", jsjson.Obj("http", jsjson.Obj("method", method, "path", "/echo")))
}

func dispatch(e *echo, input *jsjson.Object) httpapp.Result {
	return Dispatch(context.Background(), e, jsjson.MustStringify(input))
}

func headersOf(input *jsjson.Object) *jsjson.Object {
	h, _ := input.Object("headers")
	return h
}

// verifies complete UTF-8 bytes with base64=%s and preserves them
func TestCompleteUTF8Bytes(t *testing.T) {
	for _, encoded := range []bool{false, true} {
		e := &echo{}
		bytes := []byte("한글 + é\n")
		result := dispatch(e, event(bytes, encoded))
		if result.Status != 200 || string(result.Body) != string(bytes) || e.requests != 1 {
			t.Fatalf("base64=%v: %d %q", encoded, result.Status, result.Body)
		}
	}
}

// preserves binary bytes including NUL and invalid UTF-8 sequences
func TestBinaryBytes(t *testing.T) {
	e := &echo{}
	body := []byte{0, 255, 128, 13, 10, 42}
	result := dispatch(e, event(body, true))
	if !bytes.Equal(result.Body, body) || !bytes.Equal(e.observed.Body, body) {
		t.Fatal("binary body changed")
	}
}

// removes CloudFront's signed transport and every spoofed Milo field, and keeps the cookies
func TestRemovesTheSignedTransport(t *testing.T) {
	e := &echo{}
	input := event([]byte("payload"), false)
	headersOf(input).Set("x-milo-user", "forged").Set("x-milo-original-authorization", "Bearer forged")
	input.Set("cookies", []any{"session=first", "binding=second"})
	dispatch(e, input)
	h := e.observed.Header
	if h["cookie"] != "session=first; binding=second" || h["content-length"] != "7" || h["content-type"] != "text/plain" {
		t.Fatal(h)
	}
	for _, name := range []string{"authorization", "host", "x-amz-date", "x-amz-security-token", "x-amz-content-sha256",
		"x-milo-user", "x-milo-original-authorization"} {
		if _, ok := h[name]; ok {
			t.Errorf("%s reached the application", name)
		}
	}
}

// passes the installation agent token on unchanged
func TestPassesTheAgentToken(t *testing.T) {
	e := &echo{}
	input := event(nil, false)
	headersOf(input).Set("x-milo-agent-token", "agent.id.token")
	dispatch(e, input)
	if e.observed.Header["x-milo-agent-token"] != "agent.id.token" {
		t.Fatal(e.observed.Header)
	}
}

// rejects an empty or repeated installation agent token without entering the app
func TestRejectsEmptyOrRepeatedAgentToken(t *testing.T) {
	e := &echo{}
	empty := event(nil, false)
	headersOf(empty).Set("x-milo-agent-token", " ")
	// A Function URL joins a header the viewer sent twice with a comma.
	repeated := event(nil, false)
	headersOf(repeated).Set("x-milo-agent-token", "one.two.three,four.five.six")
	if dispatch(e, empty).Status != 400 || dispatch(e, repeated).Status != 400 || e.requests != 0 {
		t.Fatal("refused before the application")
	}
}

// refuses an Authorization that is not CloudFront's signature, which only a call around the distribution sends
func TestRefusesAnotherAuthorization(t *testing.T) {
	e := &echo{}
	input := event(nil, false)
	headersOf(input).Set("authorization", "Bearer bypass")
	if dispatch(e, input).Status != 400 || e.requests != 0 {
		t.Fatal("refused before the application")
	}
	unsigned := event(nil, false)
	headersOf(unsigned).Delete("authorization")
	if dispatch(e, unsigned).Status != 200 {
		t.Fatal("the application authenticates the caller itself")
	}
}

// refuses an event that is no Function URL event, or none at all
func TestRefusesOtherEvents(t *testing.T) {
	e := &echo{}
	rest := jsjson.Obj("httpMethod", "GET", "path", "/echo", "headers", jsjson.Obj(),
		"requestContext", jsjson.Obj("apiId", "api", "stage", "live"))
	for _, input := range []*jsjson.Object{rest, event(nil, false).Set("version", "1.0"),
		event(nil, false).Set("requestContext", jsjson.Obj())} {
		if dispatch(e, input).Status != 400 {
			t.Fatal(jsjson.MustStringify(input))
		}
	}
	for _, payload := range []string{"null", "{", "[]"} {
		if Dispatch(context.Background(), e, []byte(payload)).Status != 400 {
			t.Fatal(payload)
		}
	}
	if e.requests != 0 {
		t.Fatal("refused before the application")
	}
}

// rejects %s full-body hashes without entering the app
func TestRejectsWrongBodyHashes(t *testing.T) {
	for _, kind := range []string{"missing", "mismatch", "uppercase", "repeated", "empty body"} {
		e := &echo{}
		input := event([]byte("whole payload"), false)
		switch kind {
		case "missing":
			headersOf(input).Delete("x-amz-content-sha256")
		case "mismatch":
			headersOf(input).Set("x-amz-content-sha256", sha([]byte("whole")))
		case "uppercase":
			headersOf(input).Set("x-amz-content-sha256", strings.ToUpper(sha([]byte("whole payload"))))
		case "repeated":
			headersOf(input).Set("x-amz-content-sha256", sha([]byte("whole payload"))+","+sha([]byte("whole payload")))
		default:
			input = event(nil, false)
			headersOf(input).Set("x-amz-content-sha256", sha([]byte("other")))
		}
		if dispatch(e, input).Status != 400 || e.requests != 0 {
			t.Fatal(kind)
		}
	}
	e := &echo{}
	bodiless := event(nil, false)
	headersOf(bodiless).Set("x-amz-content-sha256", sha(nil))
	if dispatch(e, bodiless).Status != 200 || dispatch(e, event(nil, false)).Status != 200 {
		t.Fatal("a request without a body may state the empty body's hash or none")
	}
}

// rejects permissively decodable base64 %s
func TestRejectsPermissiveBase64(t *testing.T) {
	for _, body := range []string{"%%%%", "YQ", "YR==", "Y Q=="} {
		e := &echo{}
		input := event([]byte("a"), true).Set("body", body)
		if dispatch(e, input).Status != 400 || e.requests != 0 {
			t.Fatal(body)
		}
	}
	e := &echo{}
	if dispatch(e, event(nil, false).Set("isBase64Encoded", nil)).Status != 400 ||
		dispatch(e, event(nil, false).Set("body", 7)).Status != 400 {
		t.Fatal("a body flag or body of another type is refused")
	}
}

// rejects lossy UTF-8 and incorrect declared byte length
func TestRejectsLossyTextAndWrongLength(t *testing.T) {
	e := &echo{}
	lossy := event([]byte("�"), false).Set("body", jsjson.FromUTF16([]uint16{0xD800}))
	length := event([]byte("payload"), false)
	headersOf(length).Set("content-length", "1")
	if dispatch(e, lossy).Status != 400 || dispatch(e, length).Status != 400 || e.requests != 0 {
		t.Fatal("refused")
	}
	exact := event([]byte("payload"), false)
	headersOf(exact).Set("content-length", "7")
	if dispatch(e, exact).Status != 200 {
		t.Fatal("an exact length passes")
	}
}

// keeps the cookies of an event that also states them in the Cookie header it read them from
func TestAcceptsTheSameCookiesStatedTwice(t *testing.T) {
	e := &echo{}
	input := event(nil, false).Set("cookies", []any{"session=first", "binding=a=b"})
	headersOf(input).Set("cookie", "session=first; binding=a=b")
	if status := dispatch(e, input).Status; status != 200 || e.observed.Header["cookie"] != "session=first; binding=a=b" {
		t.Fatal(status, e.observed.Header)
	}
}

// rejects duplicate case-folded names, repeated single values and cookies stated twice with different values
func TestRejectsAmbiguousHeaders(t *testing.T) {
	e := &echo{}
	folded := event(nil, false)
	headersOf(folded).Set("x-milo-agent-token", "one.two.three").Set("X-Milo-Agent-Token", "one.two.three")
	origin := event(nil, false)
	headersOf(origin).Set("origin", "https://console.example,https://other.example")
	cookies := event(nil, false).Set("cookies", []any{"session=one"})
	headersOf(cookies).Set("cookie", "session=two")
	more := event(nil, false).Set("cookies", []any{"session=one"})
	headersOf(more).Set("cookie", "session=one; session=two")
	for _, input := range []*jsjson.Object{folded, origin, cookies, more,
		event(nil, false).Set("cookies", []any{7}), event(nil, false).Set("cookies", "session=one"),
		event(nil, false).Set("headers", jsjson.Obj("x-header", 7))} {
		if dispatch(e, input).Status != 400 {
			t.Fatal(jsjson.MustStringify(input))
		}
	}
	if e.requests != 0 {
		t.Fatal("refused before the application")
	}
}

// rejects NUL or line breaks in headers, cookies, paths and queries, and unknown methods
func TestRejectsUnreadableRequestLines(t *testing.T) {
	e := &echo{}
	for _, pair := range [][2]string{{"x-milo-agent-token", "token\x00tail"}, {"x-header", "line\r\nnext"}} {
		input := event(nil, false)
		headersOf(input).Set(pair[0], pair[1])
		if dispatch(e, input).Status != 400 {
			t.Fatal(pair[0])
		}
	}
	if dispatch(e, event(nil, false).Set("cookies", []any{"a=b\r\nc"})).Status != 400 {
		t.Fatal("cookie")
	}
	for _, path := range []string{"/echo\x00ignored", "echo", "/echo?x", "/echo#x"} {
		if dispatch(e, event(nil, false).Set("rawPath", path)).Status != 400 {
			t.Fatal(path)
		}
	}
	for _, query := range []string{"a=b#c", "a=\nb"} {
		if dispatch(e, event(nil, false).Set("rawQueryString", query)).Status != 400 {
			t.Fatal(query)
		}
	}
	trace := event(nil, false).Set("requestContext", jsjson.Obj("http", jsjson.Obj("method", "TRACE")))
	if dispatch(e, trace).Status != 400 || e.requests != 0 {
		t.Fatal("refused before the application")
	}
}

// keeps the raw query string with its repeated values in order
func TestKeepsTheRawQuery(t *testing.T) {
	e := &echo{}
	dispatch(e, event(nil, false).Set("rawQueryString", "q=first&q=second&extra=%2B&blank="))
	if e.observed.URL != "/echo?q=first&q=second&extra=%2B&blank=" {
		t.Fatal(e.observed.URL)
	}
	absent := event(nil, false)
	absent.Delete("rawQueryString")
	dispatch(e, absent)
	if e.observed.URL != "/echo" {
		t.Fatal(e.observed.URL)
	}
}

// The path reaches the application as the in-process injection parses it.
func TestPathIsParsedAsTheInjectionParsesIt(t *testing.T) {
	e := &echo{}
	dispatch(e, event(nil, false).Set("rawPath", "/api/./x/../session/%2e%2e/é"))
	if e.observed.URL != "/api/%C3%A9" {
		t.Fatal(e.observed.URL)
	}
}

// streams a complete response larger than 6 MiB through the supplied decorator
func TestStreamsLargeResponses(t *testing.T) {
	large := jsjson.MustStringify(jsjson.Obj("state", strings.Repeat("한", 3*1024*1024), "diff", "+ complete"))
	e := &echo{answer: func(*httpapp.Request) httpapp.Result {
		return httpapp.Result{Status: 200, Headers: []httpapp.Header{{Name: "content-type", Value: "application/json"}}, Body: large}
	}}
	result := Dispatch(context.Background(), e, jsjson.MustStringify(event(nil, false)))
	wire, err := io.ReadAll(NewStream(result))
	if err != nil || len(large) <= 6*1024*1024 {
		t.Fatal(err)
	}
	boundary := bytes.Index(wire, make([]byte, 8))
	if string(wire[:boundary]) != `{"statusCode":200,"headers":{"content-type":"application/json"},"cookies":[]}` || !bytes.Equal(wire[boundary+8:], large) {
		t.Fatal("prelude, eight NUL bytes, then the body exactly")
	}
	if NewStream(result).ContentType() != "application/vnd.awslambda.http-integration-response" {
		t.Fatal("content type")
	}
}

// preserves redirect status, security headers and multiple cookies through the stream
func TestStreamsRedirectsAndCookies(t *testing.T) {
	e := &echo{answer: func(*httpapp.Request) httpapp.Result {
		return httpapp.Result{Status: 302, Headers: []httpapp.Header{{Name: "location", Value: "/api/auth/callback"},
			{Name: "cache-control", Value: "no-store"}, {Name: "transfer-encoding", Value: "chunked"}},
			Cookies: []string{"one=1; HttpOnly; Secure", "two=2; HttpOnly; Secure"}, Body: []byte("redirect")}
	}}
	wire, _ := io.ReadAll(NewStream(Dispatch(context.Background(), e, jsjson.MustStringify(event(nil, false)))))
	want := `{"statusCode":302,"headers":{"location":"/api/auth/callback","cache-control":"no-store"},"cookies":["one=1; HttpOnly; Secure","two=2; HttpOnly; Secure"]}` + "\x00\x00\x00\x00\x00\x00\x00\x00redirect"
	if string(wire) != want {
		t.Fatalf("%q", wire)
	}
}

// writes exact binary response bytes without JSON/base64 wrapping
func TestStreamsExactBinaryBytes(t *testing.T) {
	body := []byte{0, 255, 13, 10, 128}
	result := Dispatch(context.Background(), &echo{}, jsjson.MustStringify(event(body, true)))
	wire, _ := io.ReadAll(NewStream(result))
	if !bytes.HasSuffix(wire, append(make([]byte, 8), body...)) || !bytes.Equal(result.Body, body) {
		t.Fatal("exact bytes")
	}
	if strings.Contains(string(Prelude(result)), "content-length") || strings.Contains(string(Prelude(result)), "connection") {
		t.Fatal("the stream states its own length and connection")
	}
}

// does not bootstrap invalid requests and retries a failed bootstrap on a later invocation
func TestHandlerLoadsOnlyForReadableRequestsAndRetries(t *testing.T) {
	var logged bytes.Buffer
	loads := 0
	e := &echo{}
	handler := NewHandler(func(context.Context) (Server, error) {
		loads++
		if loads == 1 {
			return nil, errors.New("private bootstrap diagnostics")
		}
		return e, nil
	}, slog.New(slog.NewJSONHandler(&logged, nil)))
	invalid := event([]byte("payload"), false)
	headersOf(invalid).Delete("x-amz-content-sha256")
	var statuses []int
	for _, input := range []*jsjson.Object{invalid, event(nil, false), event(nil, false), event(nil, false)} {
		statuses = append(statuses, handler.Respond(context.Background(), jsjson.MustStringify(input)).Status)
		if len(statuses) == 1 && loads != 0 {
			t.Fatal("an invalid request loads nothing")
		}
	}
	if loads != 2 {
		t.Fatal(loads)
	}
	if got := statuses; got[0] != 400 || got[1] != 503 || got[2] != 200 || got[3] != 200 {
		t.Fatal(got)
	}
	if strings.Contains(logged.String(), "private") || !strings.Contains(logged.String(), `"msg":"milo_api_request_failed","code":"internal_error"`) {
		t.Fatal(logged.String())
	}
	stream, err := handler.Invoke(context.Background(), jsjson.MustStringify(event(nil, false)))
	wire, _ := io.ReadAll(stream)
	if err != nil || !bytes.HasSuffix(wire, []byte("\x00empty")) {
		t.Fatal("the invocation streams the answer")
	}
}

// A panic while serving is answered not_ready, never a partial or second response.
func TestHandlerAnswersAPanicNotReady(t *testing.T) {
	handler := NewHandler(func(context.Context) (Server, error) {
		return &echo{answer: func(*httpapp.Request) httpapp.Result { panic("private transport failure") }}, nil
	}, nil)
	result := handler.Respond(context.Background(), jsjson.MustStringify(event(nil, false)))
	if result.Status != 503 || strings.Contains(string(result.Body), "private") {
		t.Fatal(result.Status)
	}
}
