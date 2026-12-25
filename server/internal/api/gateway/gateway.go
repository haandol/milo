// Package gateway adapts the Lambda Function URL events of the API's `live` alias to the HTTP application and
// streams its answer back in Lambda's HTTP integration response format.
//
// The URL authenticates with IAM and only the installation's CloudFront distribution may invoke it, signing each
// request through Origin Access Control, so an event's caller needs no check of its own. CloudFront replaces any
// viewer Authorization with its signature; the console authenticates with its session cookie and the
// installation agent with its token in AgentTokenHeader. A request with a body states the body's SHA-256 in
// x-amz-content-sha256, which the signature covers. An event whose headers or body could be read two ways never
// reaches the application.
package gateway

import (
	"bytes"
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"math/big"
	"regexp"
	"slices"
	"strings"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/jsjson"
)

// AgentTokenHeader carries the installation agent's ID token; CloudFront passes it on as the viewer sent it.
const AgentTokenHeader = "x-milo-agent-token"

var (
	methods       = regexp.MustCompile(`^(GET|HEAD|POST|PUT|PATCH|DELETE|OPTIONS)$`)
	headerName    = regexp.MustCompile("^[a-z0-9!#$%&'*+.^_`|~-]+$")
	strictBase64  = regexp.MustCompile(`^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$`)
	contentDigest = regexp.MustCompile(`^[a-f0-9]{64}$`)
	decimal       = regexp.MustCompile(`^\d+$`)
	errUnreadable = errors.New("gateway: unreadable event")
	// A Function URL joins a repeated header's values with commas. None of these single values holds a comma,
	// so one that does was sent more than once and could be read two ways.
	singleHeaders = map[string]bool{AgentTokenHeader: true, "x-amz-content-sha256": true, "content-length": true, "origin": true}
	// The signed transport of CloudFront's call, which the application never sees.
	transportNames = map[string]bool{"authorization": true, "x-amz-date": true, "x-amz-security-token": true, "x-amz-content-sha256": true, "content-length": true, "host": true}
	droppedAnswer  = map[string]bool{"content-length": true, "transfer-encoding": true, "connection": true}
)

// Failure is the gateway's own answer to an event it does not pass on.
func Failure(status int) httpapp.Result {
	code := "invalid_input"
	if status == 503 {
		code = "not_ready"
	}
	return httpapp.Result{
		Status:  status,
		Headers: []httpapp.Header{{Name: "content-type", Value: "application/json"}, {Name: "cache-control", Value: "no-store"}},
		Cookies: []string{},
		Body:    jsjson.MustStringify(jsjson.Obj("error", jsjson.Obj("code", code))),
	}
}

// line is a single header, cookie, path or query value: no NUL or line break.
func line(value string) bool { return !strings.ContainsAny(value, "\x00\r\n") }

// sameCookies reports whether a Cookie header states exactly the event's cookies, in their order.
func sameCookies(header string, cookies []string) bool {
	stated := strings.Split(header, ";")
	return slices.EqualFunc(stated, cookies, func(a, b string) bool { return strings.TrimSpace(a) == strings.TrimSpace(b) })
}

// headers reads the event's headers and cookies, refusing duplicate case-folded names, repeated single values
// and a Cookie header that differs from the event's cookies, before any credential is chosen. A Function URL may
// leave the header it read the cookies from in the event; the same cookies stated twice choose the same credential.
func headers(event *jsjson.Object) (map[string]string, error) {
	result := map[string]string{}
	if input, present := event.Get("headers"); present && input != nil {
		object, ok := input.(*jsjson.Object)
		if !ok {
			return nil, errUnreadable
		}
		for _, name := range object.Keys() {
			entry, _ := object.Get(name)
			key := strings.ToLower(name)
			value, isString := entry.(string)
			if _, seen := result[key]; seen || !headerName.MatchString(key) || !isString || !line(value) ||
				(singleHeaders[key] && strings.Contains(value, ",")) {
				return nil, errUnreadable
			}
			result[key] = value
		}
	}
	if input, present := event.Get("cookies"); present && input != nil {
		list, ok := input.([]any)
		if !ok {
			return nil, errUnreadable
		}
		var cookies []string
		for _, item := range list {
			cookie, ok := item.(string)
			if !ok || !line(cookie) {
				return nil, errUnreadable
			}
			cookies = append(cookies, cookie)
		}
		if stated, both := result["cookie"]; both && !sameCookies(stated, cookies) {
			return nil, errUnreadable
		}
		if len(cookies) > 0 {
			result["cookie"] = strings.Join(cookies, "; ")
		}
	}
	// CloudFront's own signature is the only Authorization a request may carry.
	if authorization, ok := result["authorization"]; ok && !strings.HasPrefix(authorization, "AWS4-HMAC-SHA256 ") {
		return nil, errUnreadable
	}
	if value, ok := result[AgentTokenHeader]; ok && jsjson.Trim(value) == "" {
		return nil, errUnreadable
	}
	return result, nil
}

// body reads the event's body without a permissive decoding that could change the bytes being authenticated.
func body(event *jsjson.Object) ([]byte, error) {
	if encoded, present := event.Get("isBase64Encoded"); present {
		if _, ok := encoded.(bool); !ok {
			return nil, errUnreadable
		}
	}
	raw, present := event.Get("body")
	if !present || raw == nil {
		return []byte{}, nil
	}
	text, ok := raw.(string)
	if !ok {
		return nil, errUnreadable
	}
	if encoded, _ := event.Get("isBase64Encoded"); encoded == true {
		if !strictBase64.MatchString(text) {
			return nil, errUnreadable
		}
		bytes, err := base64.StdEncoding.DecodeString(text)
		if err != nil || base64.StdEncoding.EncodeToString(bytes) != text {
			return nil, errUnreadable
		}
		return bytes, nil
	}
	if jsjson.HasLoneSurrogate(text) {
		return nil, errUnreadable
	}
	return []byte(text), nil
}

// Prepare checks an event and returns the request it carries, or the gateway's answer when it carries none the
// application may see.
func Prepare(payload []byte) (*httpapp.Request, *httpapp.Result) {
	parsed, err := jsjson.ParseBytes(payload)
	event, _ := parsed.(*jsjson.Object)
	if err != nil || event == nil {
		failure := Failure(400)
		return nil, &failure
	}
	request, err := prepare(event)
	if err != nil {
		failure := Failure(400)
		return nil, &failure
	}
	return request, nil
}

func prepare(event *jsjson.Object) (*httpapp.Request, error) {
	version, _ := event.String("version")
	requestContext, _ := event.Object("requestContext")
	http, _ := requestContext.Object("http")
	method, _ := http.String("method")
	path, isPath := event.String("rawPath")
	query, isQuery := event.String("rawQueryString")
	if raw, present := event.Get("rawQueryString"); !present || raw == nil {
		query, isQuery = "", true
	}
	if version != "2.0" || !methods.MatchString(method) || !isPath || !strings.HasPrefix(path, "/") ||
		!line(path) || strings.ContainsAny(path, "?#") || !isQuery || !line(query) || strings.Contains(query, "#") {
		return nil, errUnreadable
	}
	header, err := headers(event)
	if err != nil {
		return nil, err
	}
	content, err := body(event)
	if err != nil {
		return nil, err
	}
	// A request without a body may leave its hash out; one with a body states the hash of exactly that body.
	if expected, stated := header["x-amz-content-sha256"]; stated || len(content) > 0 {
		digest := sha256.Sum256(content)
		if !contentDigest.MatchString(expected) {
			return nil, errUnreadable
		}
		given, _ := hex.DecodeString(expected)
		if subtle.ConstantTimeCompare(given, digest[:]) != 1 {
			return nil, errUnreadable
		}
	}
	if length, declared := header["content-length"]; declared {
		n, ok := new(big.Int).SetString(length, 10)
		if !decimal.MatchString(length) || !ok || n.Cmp(big.NewInt(int64(len(content)))) != 0 {
			return nil, errUnreadable
		}
	}
	agent, hasAgent := header[AgentTokenHeader]
	for name := range header {
		if strings.HasPrefix(name, "x-milo-") || transportNames[name] {
			delete(header, name)
		}
	}
	if hasAgent {
		header[AgentTokenHeader] = agent
	}
	// The in-process injection the TypeScript function uses states the body's length itself.
	if len(content) > 0 {
		header["content-length"] = big.NewInt(int64(len(content))).String()
	}
	target := path
	if query != "" {
		target += "?" + query
	}
	return &httpapp.Request{Method: method, URL: httpapp.InjectTarget(target), Header: header, Body: content}, nil
}

// Server answers prepared requests.
type Server interface {
	Serve(ctx context.Context, r *httpapp.Request) httpapp.Result
}

// Answer is the application's result as the function streams it: Set-Cookie apart, and no header the stream
// states itself.
func Answer(result httpapp.Result) httpapp.Result {
	answer := httpapp.Result{Status: result.Status, Cookies: append([]string{}, result.Cookies...), Body: result.Body}
	for _, h := range result.Headers {
		if !droppedAnswer[h.Name] && h.Name != "set-cookie" {
			answer.Headers = append(answer.Headers, h)
		}
	}
	return answer
}

// Dispatch answers one event: the gateway's failure, or the application's answer to the request it carries.
func Dispatch(ctx context.Context, server Server, payload []byte) httpapp.Result {
	request, failure := Prepare(payload)
	if failure != nil {
		return *failure
	}
	return Answer(server.Serve(ctx, request))
}

// Prelude is the metadata that opens an HTTP integration response stream, as the Node.js runtime's
// HttpResponseStream.from writes it: JSON.stringify({statusCode, headers, cookies}).
func Prelude(result httpapp.Result) []byte {
	headers := jsjson.NewObject()
	for _, h := range result.Headers {
		headers.Set(h.Name, h.Value)
	}
	cookies := result.Cookies
	if cookies == nil {
		cookies = []string{}
	}
	return jsjson.MustStringify(jsjson.Obj("statusCode", result.Status, "headers", headers, "cookies", cookies))
}

// Stream is a result in Lambda's HTTP integration response stream format: the prelude, eight NUL bytes, then
// the body exactly. A Function URL in RESPONSE_STREAM mode turns it into the HTTP response.
type Stream struct {
	*bytes.Reader
}

// NewStream returns the stream of a result.
func NewStream(result httpapp.Result) *Stream {
	prelude := Prelude(result)
	wire := make([]byte, 0, len(prelude)+8+len(result.Body))
	wire = append(wire, prelude...)
	wire = append(wire, make([]byte, 8)...)
	wire = append(wire, result.Body...)
	return &Stream{bytes.NewReader(wire)}
}

// ContentType tells the Lambda runtime that this is an HTTP integration response stream.
func (*Stream) ContentType() string { return "application/vnd.awslambda.http-integration-response" }
