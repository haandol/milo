package gateway

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"strings"
	"sync"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

// openAIEndpoint is the only Responses endpoint a production key backend calls.
const openAIEndpoint = "https://api.openai.com/v1/"

// probeMaxBytes bounds the model description a probe reads.
const probeMaxBytes = 64 * 1024

// ResponsesKeyOptions configures a ResponsesKeyBackend.
type ResponsesKeyOptions struct {
	// Model is the configured model the backend verifies and serves.
	Model string
	// LoadKey reads the bearer key. It is called on every probe, never earlier: the development assembly
	// reads its key file here.
	LoadKey func(ctx context.Context) (string, error)
	// Endpoint is the OpenAI API base URL, ending in a slash; empty means https://api.openai.com/v1/.
	Endpoint string
	// AllowLocalTestURLs lets the endpoint be a plain-HTTP loopback URL, for tests and local development.
	AllowLocalTestURLs bool
}

// ResponsesKeyBackend is the development backend: an OpenAI Responses endpoint behind a bearer key. Each
// probe reads the key again and checks the endpoint; requests use the key of the latest probe, or read it on
// the first request when none ran. It is safe for concurrent use.
type ResponsesKeyBackend struct {
	options ResponsesKeyOptions
	client  *http.Client

	mu         sync.Mutex
	authorized *authorization
}

type authorization struct {
	key      string
	endpoint *url.URL
}

// NewResponsesKeyBackend returns the backend; it reads no key and checks nothing until it is used.
func NewResponsesKeyBackend(options ResponsesKeyOptions) *ResponsesKeyBackend {
	return &ResponsesKeyBackend{options: options, client: providerClient()}
}

// authorize reads the key and checks the endpoint: an endpoint other than OpenAI's (or an allowed loopback
// URL), or one with credentials, a query, a fragment or no trailing slash, is invalid input; an empty key or
// model, or a key across lines, is not ready. A key loader's own failure is returned as it is.
func (b *ResponsesKeyBackend) authorize(ctx context.Context) (*authorization, error) {
	key, err := b.options.LoadKey(ctx)
	if err != nil {
		return nil, err
	}
	invalid := domain.NewError(domain.InvalidInput)
	endpoint := b.options.Endpoint
	if endpoint == "" {
		endpoint = openAIEndpoint
	}
	u, err := ParseAbsolute(endpoint)
	if err != nil {
		return nil, invalid
	}
	if HasCredentials(u) || u.Fragment != "" || u.RawQuery != "" || !strings.HasSuffix(u.EscapedPath(), "/") {
		return nil, invalid
	}
	if Origin(u)+u.EscapedPath() != openAIEndpoint && !(b.options.AllowLocalTestURLs && IsLoopbackURL(u)) {
		return nil, invalid
	}
	if key == "" || b.options.Model == "" || strings.ContainsAny(key, "\r\n") {
		return nil, domain.NewError(domain.NotReady)
	}
	authorized := &authorization{key: key, endpoint: u}
	b.mu.Lock()
	b.authorized = authorized
	b.mu.Unlock()
	return authorized, nil
}

// Probe reads the key, checks the endpoint and verifies that the endpoint describes the configured model,
// without inference. A provider that refuses, answers past 64 KiB or describes another model is unavailable.
func (b *ResponsesKeyBackend) Probe(ctx context.Context) error {
	authorized, err := b.authorize(ctx)
	if err != nil {
		return err
	}
	unavailable := domain.NewError(domain.ToolUnavailable)
	segment, err := js.EncodeURIComponent(b.options.Model)
	if err != nil {
		return unavailable
	}
	target := resolve(authorized.endpoint, "models/"+segment)
	if target == nil {
		return unavailable
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target.String(), nil)
	if err != nil {
		return unavailable
	}
	req.Header.Set("Authorization", "Bearer "+authorized.key)
	res, err := b.client.Do(req)
	if err != nil {
		return unavailable
	}
	defer res.Body.Close()
	if res.StatusCode < 200 || res.StatusCode > 299 {
		return unavailable
	}
	body, err := readBounded(res.Body, probeMaxBytes)
	if err != nil {
		return unavailable
	}
	var model struct {
		ID json.RawMessage `json:"id"`
	}
	if err := json.Unmarshal(bytes.ToValidUTF8(body, []byte("\uFFFD")), &model); err != nil {
		return unavailable
	}
	if id, ok := jsonString(model.ID); !ok || id != b.options.Model {
		return unavailable
	}
	return nil
}

// Respond posts the body to the endpoint's responses URL with the key of the latest probe, authorizing first
// when no probe ran. It never follows a redirect.
func (b *ResponsesKeyBackend) Respond(ctx context.Context, body []byte) (*http.Response, error) {
	b.mu.Lock()
	authorized := b.authorized
	b.mu.Unlock()
	if authorized == nil {
		var err error
		if authorized, err = b.authorize(ctx); err != nil {
			return nil, err
		}
	}
	target := resolve(authorized.endpoint, "responses")
	if target == nil {
		return nil, domain.NewError(domain.InvalidInput)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, target.String(), bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+authorized.key)
	req.Header.Set("Content-Type", "application/json")
	return b.client.Do(req)
}

// resolve is the reference resolved against base, or nil when it is not a URL reference.
func resolve(base *url.URL, reference string) *url.URL {
	ref, err := url.Parse(reference)
	if err != nil {
		return nil
	}
	return base.ResolveReference(ref)
}

// errRedirect refuses every redirect a provider answers with.
var errRedirect = errors.New("redirect refused")

// providerClient is the HTTP client model backends use: it never follows a redirect and, like the
// supervisor's other provider calls, ignores proxy settings in the environment.
func providerClient() *http.Client {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	return &http.Client{
		Transport:     transport,
		CheckRedirect: func(*http.Request, []*http.Request) error { return errRedirect },
	}
}
