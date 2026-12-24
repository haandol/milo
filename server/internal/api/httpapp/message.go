package httpapp

import (
	"context"
	"net/http"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Request is one request as the application receives it.
type Request struct {
	// Method is the HTTP method; URL is the path and query string.
	Method string
	URL    string
	// Header holds lower-case names, a repeated header already joined.
	Header map[string]string
	Body   []byte

	ctx      context.Context
	path     string
	query    map[string][]string
	cookies  map[string]string
	route    string
	params   map[string]string
	parsed   any
	memo     map[any]any
	notFound bool
}

// Context is the request's context.
func (r *Request) Context() context.Context {
	if r.ctx == nil {
		return context.Background()
	}
	return r.ctx
}

// Route is the pattern of the matched route, such as "/api/session", and "" when no route matched.
func (r *Request) Route() string { return r.route }

// Param is a path parameter of the matched route.
func (r *Request) Param(name string) string { return r.params[name] }

// LookupParam returns a path parameter of the matched route and whether the route has it.
func (r *Request) LookupParam(name string) (string, bool) {
	value, ok := r.params[name]
	return value, ok
}

// HeaderValue returns the header and whether the request has it.
func (r *Request) HeaderValue(name string) (string, bool) {
	value, ok := r.Header[name]
	return value, ok
}

// Cookie returns the request's cookie of the name, read as @fastify/cookie reads the Cookie header.
func (r *Request) Cookie(name string) (string, bool) {
	if r.cookies == nil {
		r.cookies = parseCookies(r.Header["cookie"])
	}
	value, ok := r.cookies[name]
	return value, ok
}

// Query returns the query parameter's only value: false when it is absent or repeated, as a string schema of
// the parsed query refuses both.
func (r *Request) Query(name string) (string, bool) {
	values := r.query[name]
	if len(values) != 1 {
		return "", false
	}
	return values[0], true
}

// QueryValue is the query as the TypeScript routes read it (Fastify's request.query): each parameter its
// value, or the list of its values when the query repeats it. Its keys are in sorted order.
func (r *Request) QueryValue() *jsjson.Object {
	names := make([]string, 0, len(r.query))
	for name := range r.query {
		names = append(names, name)
	}
	sort.Strings(names)
	query := jsjson.NewObject()
	for _, name := range names {
		values := r.query[name]
		if len(values) == 1 {
			query.Set(name, values[0])
			continue
		}
		list := make([]any, len(values))
		for i, value := range values {
			list[i] = value
		}
		query.Set(name, list)
	}
	return query
}

// JSONBody is the request body as the TypeScript routes read it: a text body parsed with JSON.parse (a text
// it refuses is invalid_input), and Undefined when the request has no body.
func (r *Request) JSONBody() (any, error) {
	text, ok := r.parsed.(string)
	if !ok {
		return jsjson.Undefined{}, nil
	}
	value, err := jsjson.Parse(text)
	if err != nil {
		return nil, domain.NewError(domain.InvalidInput)
	}
	return value, nil
}

// Memo returns the value kept for key during this request, making it once.
func (r *Request) Memo(key any, make func() any) any {
	if r.memo == nil {
		r.memo = map[any]any{}
	}
	if value, ok := r.memo[key]; ok {
		return value
	}
	value := make()
	r.memo[key] = value
	return value
}

// Header is one response header.
type Header struct {
	Name, Value string
}

// CookieOptions are the attributes of a response cookie.
type CookieOptions struct {
	HTTPOnly bool
	Secure   bool
	// SameSite is "strict", "lax" or "none"; empty is lax, as @fastify/cookie defaults it.
	SameSite string
	Path     string
	Domain   string
	MaxAge   *int64
	Expires  *time.Time
}

type pendingCookie struct {
	key, name, value string
	options          CookieOptions
}

// Response is the response a handler builds.
type Response struct {
	status    int
	headers   []Header
	cookies   []pendingCookie
	body      []byte
	sent      bool
	hasStatus bool
}

// Status sets the status code.
func (w *Response) Status(code int) *Response {
	w.status, w.hasStatus = code, true
	return w
}

// SetHeader sets a header; a header the response has keeps its place.
func (w *Response) SetHeader(name, value string) *Response {
	name = strings.ToLower(name)
	for i := range w.headers {
		if w.headers[i].Name == name {
			w.headers[i].Value = value
			return w
		}
	}
	w.headers = append(w.headers, Header{name, value})
	return w
}

func (w *Response) header(name string) (string, bool) {
	for _, h := range w.headers {
		if h.Name == name {
			return h.Value, true
		}
	}
	return "", false
}

// SetCookie sets a response cookie as @fastify/cookie does: one cookie per name, domain and path.
func (w *Response) SetCookie(name, value string, options CookieOptions) *Response {
	path := options.Path
	if path == "" {
		path = "/"
	}
	domainKey := options.Domain
	if domainKey == "" {
		domainKey = "undefined"
	}
	key := name + ";" + domainKey + ";" + path
	for i := range w.cookies {
		if w.cookies[i].key == key {
			w.cookies[i] = pendingCookie{key, name, value, options}
			return w
		}
	}
	w.cookies = append(w.cookies, pendingCookie{key, name, value, options})
	return w
}

// ClearCookie expires a cookie as @fastify/cookie's clearCookie does.
func (w *Response) ClearCookie(name string, options CookieOptions) *Response {
	zero := int64(0)
	epoch := time.Unix(0, 0).UTC()
	if options.Path == "" {
		options.Path = "/"
	}
	options.MaxAge, options.Expires = &zero, &epoch
	return w.SetCookie(name, "", options)
}

// JSON sends value as JSON.stringify writes it.
func (w *Response) JSON(value any) error {
	body, err := jsjson.Stringify(value)
	if err != nil {
		return err
	}
	w.SetHeader("content-type", jsonContentType)
	w.body, w.sent = body, true
	return nil
}

// Redirect sends a redirect to url, 302 unless a status was set, with no body.
func (w *Response) Redirect(url string) {
	if !w.hasStatus {
		w.status = http.StatusFound
	}
	w.SetHeader("location", url)
	w.body, w.sent = nil, true
}

// serialize writes a cookie as the cookie package's stringifySetCookie does.
func (c pendingCookie) serialize() string {
	var b strings.Builder
	b.WriteString(c.name)
	b.WriteByte('=')
	if c.value != "" {
		b.WriteString(EncodeURIComponent(c.value))
	}
	o := c.options
	if o.MaxAge != nil {
		b.WriteString("; Max-Age=" + strconv.FormatInt(*o.MaxAge, 10))
	}
	if o.Domain != "" {
		b.WriteString("; Domain=" + o.Domain)
	}
	if o.Path != "" {
		b.WriteString("; Path=" + o.Path)
	}
	if o.Expires != nil {
		b.WriteString("; Expires=" + o.Expires.UTC().Format(http.TimeFormat))
	}
	if o.HTTPOnly {
		b.WriteString("; HttpOnly")
	}
	if o.Secure {
		b.WriteString("; Secure")
	}
	switch strings.ToLower(o.SameSite) {
	case "strict":
		b.WriteString("; SameSite=Strict")
	case "none":
		b.WriteString("; SameSite=None")
	default:
		b.WriteString("; SameSite=Lax")
	}
	return b.String()
}

// parseCookies reads a Cookie header as the cookie package's parseCookie does: the first value of a name wins
// and a value with an escape that does not decode is kept as written.
func parseCookies(header string) map[string]string {
	cookies := map[string]string{}
	if len(header) < 2 {
		return cookies
	}
	trim := func(s string) string { return strings.Trim(s, " \t") }
	index := 0
	for index < len(header) {
		eq := strings.IndexByte(header[index:], '=')
		if eq == -1 {
			break
		}
		eq += index
		end := strings.IndexByte(header[index:], ';')
		if end == -1 {
			end = len(header)
		} else {
			end += index
		}
		if eq > end {
			// The pair before the next "=" has no value; read again from the semicolon before it.
			index = strings.LastIndexByte(header[:eq], ';') + 1
			continue
		}
		key := trim(header[index:eq])
		if _, seen := cookies[key]; !seen {
			value := trim(header[eq+1 : end])
			if strings.Contains(value, "%") {
				if decoded, err := decodeURIComponent(value); err == nil {
					value = decoded
				}
			}
			cookies[key] = value
		}
		index = end + 1
	}
	return cookies
}
