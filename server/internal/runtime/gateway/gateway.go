// Package gateway is the work runtime's trusted model gateway. The runtime supervisor alone holds model
// authentication; the coding CLI receives only the gateway's loopback Responses URL, which its generated
// commands cannot reach from their separate network namespace. The gateway forwards Responses requests for
// the one configured model to a Backend that authenticates them, never widens what a request may do, and
// records the calls it forwards.
package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/modelcalls"
)

const (
	// maxRequestBytes is the largest request body the gateway reads.
	maxRequestBytes = 8 * 1024 * 1024
	// maxResponseBytes is the largest answer the gateway relays; a longer one is cut off as broken.
	maxResponseBytes = 32 * 1024 * 1024
	// probeTimeout bounds a model probe.
	probeTimeout = 10 * time.Second
	// requestTimeout bounds receiving a whole request; headersTimeout bounds receiving its headers.
	requestTimeout = 30 * time.Second
	headersTimeout = 10 * time.Second
	// maxHeaderBytes bounds a request's headers, which the gateway never reads or forwards.
	maxHeaderBytes = 16 * 1024
	// responsesPath is the only route the gateway serves.
	responsesPath = "/v1/responses"
)

// Backend authenticates model requests for the gateway. Authentication stays in the supervisor; the task
// never sees it.
type Backend interface {
	// Probe verifies the configured model identity without inference.
	Probe(ctx context.Context) error
	// Respond sends one Responses request body to the model provider and returns its answer as is. The
	// caller closes the answer's body. The gateway calls it again for the same body after a transient
	// refusal, so each call authenticates on its own.
	Respond(ctx context.Context, body []byte) (*http.Response, error)
}

// ProbeModel verifies the configured model identity without inference, within ten seconds. The runtime calls
// it only after the native sandbox probe.
func ProbeModel(ctx context.Context, backend Backend) error {
	ctx, cancel := context.WithTimeout(ctx, probeTimeout)
	defer cancel()
	return backend.Probe(ctx)
}

// Gateway is a running loopback Responses broker. It accepts only POST /v1/responses for its model, with
// function, custom or namespace tools wherever it declares them and never in the background, forwards each request with store set to
// false, and relays an event stream or JSON answer of at most 32 MiB. Request headers, redirects, other URLs
// and hosted tools cannot widen what it forwards. A request the provider refuses transiently before answering
// is tried again within a bounded budget, as one recorded call. Every refusal answers a fixed message.
type Gateway struct {
	model    string
	backend  Backend
	ctx      context.Context
	recorder *modelcalls.Recorder
	retry    retryPolicy
	server   *http.Server
	baseURL  string

	mu       sync.Mutex
	closing  bool
	pending  map[*forwarding]struct{}
	handlers sync.WaitGroup
	// tokens is the work's token limit once LimitTokens set one.
	tokens *tokenLimit
}

// tokenLimit is the tokens the gateway's calls may report before it refuses more, and what it calls once they
// did.
type tokenLimit struct {
	limit     int64
	exhausted func()
	reached   bool
}

// Start listens on an ephemeral loopback port and serves the gateway for model through backend until Close.
// Once ctx ends the gateway refuses new requests and cancels the ones it is forwarding.
func Start(ctx context.Context, model string, backend Backend) (*Gateway, error) {
	return start(ctx, model, backend, defaultRetry)
}

func start(ctx context.Context, model string, backend Backend, retry retryPolicy) (*Gateway, error) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, fmt.Errorf("listen for the model gateway: %w", err)
	}
	address, ok := listener.Addr().(*net.TCPAddr)
	if !ok {
		listener.Close()
		return nil, domain.NewError(domain.ToolUnavailable)
	}
	g := &Gateway{
		model:    model,
		backend:  backend,
		ctx:      ctx,
		recorder: modelcalls.NewRecorder(nil),
		retry:    retry,
		baseURL:  "http://127.0.0.1:" + strconv.Itoa(address.Port) + "/v1",
		pending:  map[*forwarding]struct{}{},
	}
	g.server = &http.Server{
		Handler:           http.HandlerFunc(g.serve),
		ReadHeaderTimeout: headersTimeout,
		MaxHeaderBytes:    maxHeaderBytes,
		ErrorLog:          discardLog,
	}
	go func() { _ = g.server.Serve(listener) }()
	return g, nil
}

// LimitTokens limits the work's model calls to limit tokens: once the calls the gateway forwarded reported that
// many input and output tokens together, it refuses every later call and calls exhausted, once. Calls already
// being forwarded finish. Setting a limit again replaces it.
func (g *Gateway) LimitTokens(limit int64, exhausted func()) {
	g.mu.Lock()
	g.tokens = &tokenLimit{limit: limit, exhausted: exhausted}
	g.mu.Unlock()
	g.settleTokens()
}

// Tokens are the input and output tokens the calls the gateway forwarded reported.
func (g *Gateway) Tokens() (input, output int64) { return g.recorder.Tokens() }

// tokensReached reports whether the gateway's token limit was reached.
func (g *Gateway) tokensReached() bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	return g.tokens != nil && g.tokens.reached
}

// settleTokens marks the token limit reached once the calls reported it, and calls its exhausted once.
func (g *Gateway) settleTokens() {
	input, output := g.recorder.Tokens()
	g.mu.Lock()
	limit := g.tokens
	if limit == nil || limit.reached || input+output < limit.limit {
		g.mu.Unlock()
		return
	}
	limit.reached = true
	g.mu.Unlock()
	if limit.exhausted != nil {
		limit.exhausted()
	}
}

// BaseURL is the Responses base URL the coding CLI uses, http://127.0.0.1:<port>/v1.
func (g *Gateway) BaseURL() string { return g.baseURL }

// Calls is the model calls this gateway forwarded, as metadata without content or reasoning; agent-trace
// evidence only.
func (g *Gateway) Calls() []modelcalls.Call { return g.recorder.Calls() }

// Close stops the gateway: it cancels every request it is forwarding, closes every connection and waits for
// their handlers to end. Closing again does nothing.
func (g *Gateway) Close() error {
	g.mu.Lock()
	if g.closing {
		g.mu.Unlock()
		return nil
	}
	g.closing = true
	for request := range g.pending {
		request.cancel()
	}
	g.mu.Unlock()
	err := g.server.Close()
	g.handlers.Wait()
	return err
}

// forwarding is a request the gateway is forwarding; cancel stops it.
type forwarding struct{ cancel context.CancelFunc }

// admit registers a request the gateway forwards, or reports that the gateway no longer forwards any.
func (g *Gateway) admit(request *forwarding) bool {
	g.mu.Lock()
	defer g.mu.Unlock()
	if g.closing || g.ctx.Err() != nil {
		return false
	}
	g.pending[request] = struct{}{}
	g.handlers.Add(1)
	return true
}

func (g *Gateway) release(request *forwarding) {
	g.mu.Lock()
	delete(g.pending, request)
	g.mu.Unlock()
	g.handlers.Done()
}

// discardLog keeps the server's own messages, which could carry request details, out of the logs.
var discardLog = log.New(io.Discard, "", 0)

// errBroken is a relayed answer that went past its limit or broke off.
var errBroken = errors.New("model answer broken")

func (g *Gateway) serve(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost || r.RequestURI != responsesPath {
		refuse(w, http.StatusForbidden)
		return
	}
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()
	stop := context.AfterFunc(g.ctx, cancel)
	defer stop()
	request := &forwarding{cancel: cancel}
	if !g.admit(request) {
		refuse(w, http.StatusForbidden)
		return
	}
	defer g.release(request)
	// A work whose calls used its tokens makes no more.
	if g.tokensReached() {
		refuse(w, http.StatusForbidden)
		return
	}
	defer g.settleTokens()

	control := http.NewResponseController(w)
	_ = control.SetReadDeadline(time.Now().Add(requestTimeout))
	raw, err := readBounded(r.Body, maxRequestBytes)
	if err != nil {
		refuse(w, http.StatusBadGateway)
		return
	}
	_ = control.SetReadDeadline(time.Time{})
	body, err := forwardBody(raw, g.model)
	if err != nil {
		refuse(w, http.StatusBadGateway)
		return
	}
	// Recording reads what is forwarded; it never changes or delays the caller's answer. Retried attempts
	// are one call, timed from the first attempt, as Codex made one request.
	capture := g.recorder.Begin(body)
	upstream, err := g.respond(ctx, body)
	if err != nil {
		capture.End(false)
		refuse(w, http.StatusBadGateway)
		return
	}
	defer upstream.Body.Close()
	kind := upstream.Header.Get("Content-Type")
	stream := strings.HasPrefix(kind, "text/event-stream")
	if upstream.StatusCode < 200 || upstream.StatusCode > 299 || !stream && !strings.HasPrefix(kind, "application/json") {
		capture.End(false)
		refuse(w, http.StatusBadGateway)
		return
	}
	capture.Streaming(stream)
	w.Header().Set("Content-Type", kind)
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(http.StatusOK)
	if err := relay(w, control, upstream.Body, capture); err != nil {
		cancel()
		capture.End(false)
		// The answer has begun, so the caller learns of the failure by the connection breaking off rather
		// than by an answer that looks complete.
		panic(http.ErrAbortHandler)
	}
	capture.End(true)
}

// relay copies the provider's answer to the caller as it arrives, up to maxResponseBytes.
func relay(w io.Writer, control *http.ResponseController, body io.Reader, capture *modelcalls.Capture) error {
	buffer := make([]byte, 32*1024)
	received := 0
	for {
		n, err := body.Read(buffer)
		if n > 0 {
			received += n
			if received > maxResponseBytes {
				return errBroken
			}
			capture.Chunk(buffer[:n])
			if _, err := w.Write(buffer[:n]); err != nil {
				return err
			}
			if err := control.Flush(); err != nil {
				return err
			}
		}
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
	}
}

// refuse answers a request the gateway does not forward, with a fixed message.
func refuse(w http.ResponseWriter, status int) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_, _ = io.WriteString(w, `{"error":{"message":"Model request unavailable."}}`)
}

// readBounded reads all of r, failing as invalid input past maxBytes.
func readBounded(r io.Reader, maxBytes int64) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(r, maxBytes+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > maxBytes {
		return nil, domain.NewError(domain.InvalidInput)
	}
	return data, nil
}
