// Package httpapp is the API's HTTP application: the routes the Go server serves, behind the same request and
// response guards the TypeScript application (a Fastify instance) kept on every route — the Origin check for unsafe
// methods, the body limit and parsers, the authenticate-then-scope hook of installation-agent requests, the fixed
// public failures and the security headers — answering with the same status, headers and bytes.
package httpapp

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	// BodyLimit is the largest request body, in bytes.
	BodyLimit = 2 * 1024 * 1024
	// wakeWait bounds the change announcement after a successful unsafe request. The request waits for it, since
	// a Lambda function is frozen once it answered; a send that takes longer is let go, and the scheduled pass
	// finds the committed change.
	wakeWait        = 500 * time.Millisecond
	jsonContentType = "application/json; charset=utf-8"
	// ContentSecurityPolicy is the policy every response carries.
	ContentSecurityPolicy = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'"
)

// Handler serves one route. A handler answers with a JSON value (sent as the body), or sends its own response
// (a redirect) and answers nil; an error is answered as its public failure.
type Handler func(r *Request, w *Response) (any, error)

// PreHandler runs before the handler of every request, a request no route matches included, and can refuse it.
type PreHandler func(r *Request) error

// ResponseCheck runs once a request was answered with a status below 400, after the change announcement, and
// can still refuse the answer: its failure replaces the status and body (see SetResponseCheck).
type ResponseCheck func(r *Request) error

// Options configure an App.
type Options struct {
	// WebOrigins are the origins an unsafe request with an Origin header may come from.
	WebOrigins []string
	// Wake announces a committed change after a successful unsafe request; it is waited for at most half a
	// second and its failure is ignored.
	Wake func(ctx context.Context) error
	// Changes tracks what a request changes: it returns the request's context and a report, read once the request
	// succeeded, of whether it changed something the control loop reacts to; only such a request is announced. Nil
	// announces every successful unsafe request.
	Changes func(ctx context.Context) (context.Context, func() bool)
	// APINotFound answers an unknown /api/ path with the not_found failure, as the TypeScript application does
	// when it also serves the console; otherwise Fastify's default not-found answer.
	APINotFound bool
	// Now is the clock of the Date header; time.Now when nil.
	Now func() time.Time
	// Message answers the text of a public failure that carries its own, as a TypeScript DomainError subclass
	// that sets its message does (a refused factory draft with its reasons, for one); false keeps the
	// category's message. An error implementing PublicMessage carries its own without it.
	Message func(err error) (string, bool)
}

// PublicMessage is a public failure whose text people read is its own rather than its category's. Only a failure
// whose text is fixed by Milo or names its own rules may carry one; never a provider's or an internal error's.
type PublicMessage interface {
	error
	PublicMessage() string
}

type route struct {
	method   string
	pattern  string
	segments []string
	handler  Handler
}

// App serves the routes registered on it.
type App struct {
	options       Options
	routes        []route
	preHandler    PreHandler
	responseCheck ResponseCheck
}

// New returns an App without routes.
func New(options Options) *App {
	if options.Now == nil {
		options.Now = time.Now
	}
	return &App{options: options}
}

// SetPreHandler sets the hook that runs before every handler.
func (a *App) SetPreHandler(hook PreHandler) { a.preHandler = hook }

// SetResponseCheck sets the check of every answer below 400 (Fastify's onSend hook): a failure it answers is
// sent instead, as its public failure with the content type application/json, the other headers kept.
func (a *App) SetResponseCheck(check ResponseCheck) { a.responseCheck = check }

// Handle registers a route; a pattern segment ":name" is a path parameter. A GET route also serves HEAD.
func (a *App) Handle(method, pattern string, handler Handler) {
	a.routes = append(a.routes, route{method, pattern, strings.Split(pattern, "/"), handler})
}

// Routes are the registered routes as "METHOD /pattern".
func (a *App) Routes() []string {
	var names []string
	for _, r := range a.routes {
		names = append(names, r.method+" "+r.pattern)
	}
	return names
}

func (a *App) match(method, path string) (*route, map[string]string) {
	if method == http.MethodHead {
		method = http.MethodGet
	}
	segments := strings.Split(path, "/")
	var best *route
	var bestParams map[string]string
	bestStatic := -1
	for i := range a.routes {
		candidate := &a.routes[i]
		if candidate.method != method || len(candidate.segments) != len(segments) {
			continue
		}
		params, static, ok := map[string]string{}, 0, true
		for k, segment := range candidate.segments {
			if strings.HasPrefix(segment, ":") {
				if segments[k] == "" {
					ok = false
					break
				}
				value, err := decodeURIComponent(segments[k])
				if err != nil {
					value = segments[k]
				}
				params[segment[1:]] = value
			} else if segment == segments[k] {
				static++
			} else {
				ok = false
				break
			}
		}
		if ok && static > bestStatic {
			best, bestParams, bestStatic = candidate, params, static
		}
	}
	return best, bestParams
}

// Serves reports whether a request of the method to the path (without its query) has a route here.
func (a *App) Serves(method, path string) bool {
	decoded, err := routePath(path)
	if err != nil {
		return false
	}
	found, _ := a.match(method, decoded)
	return found != nil
}

// Result is a complete response: status, headers in order (Set-Cookie apart), cookies and body.
type Result struct {
	Status  int
	Headers []Header
	Cookies []string
	Body    []byte
}

// Header returns the result's header of the lower-case name.
func (r Result) Header(name string) (string, bool) {
	for _, h := range r.Headers {
		if h.Name == name {
			return h.Value, true
		}
	}
	return "", false
}

var bodyMethods = map[string]bool{"DELETE": true, "OPTIONS": true, "PATCH": true, "PUT": true, "POST": true}

// errParser is a body Fastify has no parser for or cannot read, which its error handler answers as an
// internal error.
var errParser = errors.New("httpapp: unreadable body")

// mediaType is the lower-case media type of a Content-Type header as Fastify's ContentType reads it, and ""
// when the header is not a valid content type.
func mediaType(header string) string {
	token := func(s string) bool {
		if s == "" {
			return false
		}
		for i := 0; i < len(s); i++ {
			c := s[i]
			if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || strings.IndexByte("!#$%&'*+.^_`|~-", c) >= 0) {
				return false
			}
		}
		return true
	}
	if header == "" || header == "undefined" {
		return ""
	}
	media := header
	if semicolon := strings.IndexByte(header, ';'); semicolon >= 0 {
		media = header[:semicolon]
	}
	media = strings.ToLower(media)
	slash := strings.IndexByte(media, '/')
	if slash == -1 {
		return ""
	}
	kind := strings.TrimLeft(media[:slash], " \t\n\r\v\f")
	subtype := strings.TrimRight(media[slash+1:], " \t\n\r\v\f")
	if !token(kind) || !token(subtype) {
		return ""
	}
	return kind + "/" + subtype
}

// readBody reads the request body as Fastify does for a method that has one: JSON and plain text are kept
// as text (decoded as UTF-8); a body of another type, or past the limit, is unreadable.
func readBody(r *Request) error {
	if !bodyMethods[r.Method] {
		return nil
	}
	contentType, typed := r.Header["content-type"]
	if !typed {
		length, declared := r.Header["content-length"]
		_, chunked := r.Header["transfer-encoding"]
		if !chunked && (!declared || length == "0") {
			return nil
		}
		if r.notFound {
			return nil
		}
		return errParser
	}
	switch mediaType(contentType) {
	case "application/json", "text/plain":
	default:
		if r.notFound {
			return nil
		}
		return errParser
	}
	if length, declared := r.Header["content-length"]; declared {
		if n, err := strconv.ParseInt(length, 10, 64); err == nil && n > BodyLimit {
			return errParser
		}
	}
	if len(r.Body) > BodyLimit {
		return errParser
	}
	r.parsed = jsjson.DecodeUTF8(r.Body)
	return nil
}

// failure is the public failure body of an error, as the TypeScript error handler writes it: the category and
// its message, or the failure's own message when it carries one (see Options.Message).
func (a *App) failure(err error) (int, []byte) {
	public := domain.Safe(err)
	message := public.Code.Message()
	if errors.Is(err, errParser) {
		public = domain.NewError(domain.InternalError)
		message = public.Code.Message()
	} else if public.Code != domain.InternalError {
		var own PublicMessage
		if errors.As(err, &own) {
			message = own.PublicMessage()
		} else if a.options.Message != nil {
			if text, ok := a.options.Message(err); ok {
				message = text
			}
		}
	}
	return public.Code.Status(), jsjson.MustStringify(jsjson.Obj("error",
		jsjson.Obj("code", string(public.Code), "message", message)))
}

// Serve answers one request. The request is dispatched as Fastify dispatches it: the Origin check, the body,
// the pre-handler hook, the route or the not-found answer, then the response guards.
func (a *App) Serve(ctx context.Context, r *Request) (result Result) {
	r.ctx = ctx
	var changed func() bool
	if a.options.Wake != nil && a.options.Changes != nil && !safeMethod(r.Method) {
		r.ctx, changed = a.options.Changes(ctx)
	}
	path, query, _ := strings.Cut(r.URL, "?")
	r.query = parseQuery(query)
	decoded, err := routePath(path)
	if err != nil {
		return a.badURL(r.URL)
	}
	r.path = decoded
	found, params := a.match(r.Method, decoded)
	if found != nil {
		r.route, r.params = found.pattern, params
	} else {
		r.notFound = true
	}
	w := &Response{status: http.StatusOK}
	run := func() (err error) {
		defer func() {
			if recovered := recover(); recovered != nil {
				err = fmt.Errorf("httpapp: handler panic: %v", recovered)
			}
		}()
		// The Origin check (onRequest).
		if origin := r.Header["origin"]; origin != "" && !safeMethod(r.Method) {
			allowed := false
			for _, web := range a.options.WebOrigins {
				allowed = allowed || web == origin
			}
			if !allowed {
				return domain.NewError(domain.Forbidden)
			}
		}
		if err := readBody(r); err != nil {
			return err
		}
		if a.preHandler != nil {
			if err := a.preHandler(r); err != nil {
				return err
			}
		}
		if found == nil {
			a.notFound(r, w)
			return nil
		}
		value, err := found.handler(r, w)
		if err != nil {
			return err
		}
		if !w.sent {
			return w.JSON(value)
		}
		return nil
	}
	if err := run(); err != nil {
		status, body := a.failure(err)
		w.status = status
		w.SetHeader("content-type", jsonContentType)
		w.body, w.sent = body, true
	}
	// The response guards (onSend).
	if a.options.Wake != nil && w.status < 400 && !safeMethod(r.Method) && (changed == nil || changed()) {
		wake, cancel := context.WithTimeout(context.WithoutCancel(ctx), wakeWait)
		done := make(chan struct{})
		go func() {
			defer close(done)
			defer func() { _ = recover() }()
			_ = a.options.Wake(wake)
		}()
		select {
		case <-done:
		case <-wake.Done():
		}
		cancel()
	}
	if a.responseCheck != nil && w.status < 400 {
		if err := a.check(r); err != nil {
			status, body := a.failure(err)
			w.status = status
			w.SetHeader("content-type", "application/json")
			w.body, w.sent = body, true
		}
	}
	w.SetHeader("x-content-type-options", "nosniff")
	w.SetHeader("referrer-policy", "no-referrer")
	w.SetHeader("cache-control", "no-store")
	w.SetHeader("content-security-policy", ContentSecurityPolicy)
	result.Status = w.status
	result.Headers = append(w.headers, Header{"date", a.options.Now().UTC().Format(http.TimeFormat)})
	for _, c := range w.cookies {
		result.Cookies = append(result.Cookies, c.serialize())
	}
	if r.Method != http.MethodHead {
		result.Body = w.body
	}
	if result.Body == nil {
		result.Body = []byte{}
	}
	return result
}

// check runs the response check, a panic in it answered as an internal error.
func (a *App) check(r *Request) (err error) {
	defer func() {
		if recovered := recover(); recovered != nil {
			err = fmt.Errorf("httpapp: response check panic: %v", recovered)
		}
	}()
	return a.responseCheck(r)
}

func safeMethod(method string) bool {
	return method == http.MethodGet || method == http.MethodHead || method == http.MethodOptions
}

func (a *App) notFound(r *Request, w *Response) {
	w.status = http.StatusNotFound
	if a.options.APINotFound && strings.HasPrefix(r.URL, "/api/") {
		_ = w.JSON(jsjson.Obj("error", jsjson.Obj("code", string(domain.NotFound), "message", domain.NotFound.Message())))
		return
	}
	_ = w.JSON(jsjson.Obj("message", "Route "+r.Method+":"+r.URL+" not found", "error", "Not Found", "statusCode", 404))
}

// badURL is Fastify's answer to a path that does not decode, which no hook sees.
func (a *App) badURL(url string) Result {
	return Result{
		Status: http.StatusBadRequest,
		Headers: []Header{
			{"content-type", "application/json"},
			{"date", a.options.Now().UTC().Format(http.TimeFormat)},
		},
		Body: jsjson.MustStringify(jsjson.Obj("error", "Bad Request", "code", "FST_ERR_BAD_URL",
			"message", "'"+url+"' is not a valid url component", "statusCode", 400)),
	}
}
