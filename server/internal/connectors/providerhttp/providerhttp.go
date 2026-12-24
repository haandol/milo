// Package providerhttp is the HTTP client every REST provider connector sends through. It only reaches the
// origins the operator allowed, never sends credentials through a redirect, bounds each request's time and
// answer size, and answers a fixed failure category instead of the provider's text.
package providerhttp

import (
	"bytes"
	"context"
	"errors"
	"io"
	"net/http"
	"net/url"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Timeout is how long one provider request may take.
const Timeout = 15 * time.Second

// MaxBytes is the largest provider answer read.
const MaxBytes = 16 * 1024 * 1024

// Bounded returns a context that ends after Timeout, or sooner when ctx ends.
func Bounded(ctx context.Context) (context.Context, context.CancelFunc) {
	return context.WithTimeout(ctx, Timeout)
}

// Client sends provider requests to allowed origins.
type Client struct {
	allowedOrigins []string
	allowLoopback  bool
	// Transport sends the requests; nil uses http.DefaultTransport.
	Transport http.RoundTripper
}

// New returns a client for the allowed origins. With allowLoopback, plain http to 127.0.0.1, localhost or
// [::1] is allowed too, for local providers.
func New(allowedOrigins []string, allowLoopback bool) *Client {
	return &Client{allowedOrigins: slices.Clone(allowedOrigins), allowLoopback: allowLoopback}
}

// ValidateOrigin returns the origin of `origin` when it is one of the allowed origins, without credentials,
// over https (or loopback http when allowed). A disallowed one is invalid_input; a text that is not a URL is
// an error of no public category.
func (c *Client) ValidateOrigin(origin string) (string, error) {
	u, err := values.ParseWebURL(origin)
	if err != nil {
		return "", err
	}
	o := values.Origin(u)
	if u.User != nil || !slices.Contains(c.allowedOrigins, o) {
		return "", domain.NewError(domain.InvalidInput)
	}
	host := u.Hostname()
	if !(u.Scheme == "https" || (c.allowLoopback && u.Scheme == "http" &&
		(host == "127.0.0.1" || host == "localhost" || host == "::1"))) {
		return "", domain.NewError(domain.InvalidInput)
	}
	return o, nil
}

// Options shape one request.
type Options struct {
	// Method defaults to GET.
	Method string
	// Body, when not nil, is sent as JSON (a jsjson value).
	Body any
	// Mutating overrides whether the request changes provider state; by default every method other than GET
	// and HEAD does. A failed mutating request is outcome_unknown, never retried; a failed read is
	// provider_unavailable.
	Mutating *bool
	// Missing answers null for a 404.
	Missing bool
	// Gone answers null for a deleted (410) or moved (301) resource. The move is never followed: the request
	// asks for the redirect itself instead of failing on it, and nothing is sent to its location.
	Gone bool
	// BeforeSend runs right before the request is sent; its failure keeps the request unsent.
	BeforeSend func(ctx context.Context) error
	// OnHeaders sees the answer's headers before its status is judged.
	OnHeaders func(http.Header)
	// Denied, when set, reads the JSON body of a 400 answer: a body it reports as a refusal of the credential
	// is provider_denied, as a GraphQL server answers an operation the credential may not perform. Any other
	// 400 answer stays a failure as without it.
	Denied func(body any) bool
}

// Request sends one request to `path` on `origin` and returns its JSON answer (a jsjson value, nil for none).
// Redirects never receive credentials, and an ambiguous write is reported as outcome_unknown without a retry.
// 401 and 403 are provider_denied; 405, 409, 412 and 422 are conflict.
func (c *Client) Request(ctx context.Context, origin, path string, headers map[string]string, options Options) (any, error) {
	base, err := c.ValidateOrigin(origin)
	if err != nil {
		return nil, err
	}
	baseURL, _ := url.Parse(base)
	reference, err := url.Parse(path)
	if err != nil {
		return nil, values.ErrURL
	}
	target := baseURL.ResolveReference(reference)
	if values.Origin(target) != base {
		return nil, domain.NewError(domain.InvalidInput)
	}
	method := options.Method
	if method == "" {
		method = http.MethodGet
	}
	mutating := method != http.MethodGet && method != http.MethodHead
	if options.Mutating != nil {
		mutating = *options.Mutating
	}
	unclear := domain.ProviderUnavailable
	if mutating {
		unclear = domain.OutcomeUnknown
	}
	value, err := c.send(ctx, target, method, headers, options, unclear)
	if err != nil {
		var public *domain.Error
		if errors.As(err, &public) {
			return nil, err
		}
		return nil, domain.NewError(unclear)
	}
	return value, nil
}

func (c *Client) send(ctx context.Context, target *url.URL, method string, headers map[string]string, options Options, unclear domain.Code) (any, error) {
	if options.BeforeSend != nil {
		if err := options.BeforeSend(ctx); err != nil {
			return nil, err
		}
	}
	var body io.Reader
	if options.Body != nil {
		encoded, err := jsjson.Stringify(options.Body)
		if err != nil {
			return nil, err
		}
		body = bytes.NewReader(encoded)
	}
	ctx, cancel := Bounded(ctx)
	defer cancel()
	request, err := http.NewRequestWithContext(ctx, method, target.String(), body)
	if err != nil {
		return nil, err
	}
	request.Header.Set("accept", "application/json")
	for name, value := range headers {
		request.Header.Set(name, value)
	}
	if options.Body != nil {
		request.Header.Set("content-type", "application/json")
	}
	client := &http.Client{
		Transport: c.Transport,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			if options.Gone {
				return http.ErrUseLastResponse
			}
			return errors.New("providerhttp: redirect refused")
		},
	}
	response, err := client.Do(request)
	if err != nil {
		return nil, err
	}
	defer response.Body.Close()
	if options.OnHeaders != nil {
		options.OnHeaders(response.Header)
	}
	status := response.StatusCode
	if options.Gone && (status == http.StatusMovedPermanently || status == http.StatusGone) {
		return nil, nil
	}
	if status == http.StatusNotFound && options.Missing {
		return nil, nil
	}
	switch status {
	case http.StatusUnauthorized, http.StatusForbidden:
		return nil, domain.NewError(domain.ProviderDenied)
	case http.StatusConflict, http.StatusPreconditionFailed, http.StatusUnprocessableEntity, http.StatusMethodNotAllowed:
		return nil, domain.NewError(domain.Conflict)
	}
	if status == http.StatusBadRequest && options.Denied != nil {
		if body, err := readJSON(response.Body); err == nil && body != nil && options.Denied(body) {
			return nil, domain.NewError(domain.ProviderDenied)
		}
		return nil, domain.NewError(unclear)
	}
	if status < 200 || status > 299 {
		return nil, domain.NewError(unclear)
	}
	if status == http.StatusNoContent {
		return nil, nil
	}
	value, err := readJSON(response.Body)
	if errors.Is(err, errTooLarge) {
		return nil, domain.NewError(unclear)
	}
	return value, err
}

var errTooLarge = errors.New("providerhttp: answer too large")

// readJSON is the JSON value of an answer's body, nil for an empty one; a body over MaxBytes is errTooLarge.
func readJSON(body io.Reader) (any, error) {
	data, err := io.ReadAll(io.LimitReader(body, MaxBytes+1))
	if err != nil {
		return nil, err
	}
	if len(data) > MaxBytes {
		return nil, errTooLarge
	}
	text := jsjson.DecodeUTF8(data)
	if text == "" {
		return nil, nil
	}
	return jsjson.Parse(text)
}

// Pages reads the items of `path`'s numbered pages of 100 from the first page up to its first short page. A
// path with a full thousandth page is provider_unavailable.
func (c *Client) Pages(ctx context.Context, origin, path string, headers map[string]string) ([]any, error) {
	return c.PageRange(ctx, origin, path, headers, 1, -1)
}

// PageRange reads the items of `path`'s numbered pages of 100, from page `from` up to its first short page,
// reading at most `count` pages (no bound when count is negative). A page number outside 1 to 1000, an answer
// that is not a list, or a full thousandth page is provider_unavailable.
func (c *Client) PageRange(ctx context.Context, origin, path string, headers map[string]string, from, count int) ([]any, error) {
	output := []any{}
	separator := "?"
	if strings.Contains(path, "?") {
		separator = "&"
	}
	for page := from; count < 0 || page < from+count; page++ {
		if page < 1 || page > 1000 {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		answer, err := c.Request(ctx, origin, path+separator+"per_page=100&page="+strconv.Itoa(page), headers, Options{})
		if err != nil {
			return nil, err
		}
		items, ok := answer.([]any)
		if !ok {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		output = append(output, items...)
		if len(items) < 100 {
			return output, nil
		}
		if page == 1000 {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
	}
	return output, nil
}
