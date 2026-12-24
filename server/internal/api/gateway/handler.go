package gateway

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"sync"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/domain"
)

// Handler is the Lambda function's handler. It prepares each event before it loads the application, so an
// event the gateway refuses never starts it; it keeps a successfully loaded application for later invocations
// and loads again after a failed load.
type Handler struct {
	load func(ctx context.Context) (Server, error)
	log  *slog.Logger

	mu     sync.Mutex
	server Server
}

// NewHandler returns the handler of the application load returns.
func NewHandler(load func(ctx context.Context) (Server, error), log *slog.Logger) *Handler {
	return &Handler{load: load, log: log}
}

func (h *Handler) application(ctx context.Context) (Server, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.server != nil {
		return h.server, nil
	}
	server, err := h.load(ctx)
	if err != nil {
		return nil, err
	}
	h.server = server
	return server, nil
}

// Respond answers one event with the complete result the stream will carry. A failure to load or serve is
// logged as a fixed code only, never a provider message or request data, and answered not_ready.
func (h *Handler) Respond(ctx context.Context, payload []byte) (result httpapp.Result) {
	defer func() {
		if recovered := recover(); recovered != nil {
			result = h.failed(fmt.Errorf("gateway: panic: %v", recovered))
		}
	}()
	request, failure := Prepare(payload)
	if failure != nil {
		return *failure
	}
	server, err := h.application(ctx)
	if err != nil {
		return h.failed(err)
	}
	return Answer(server.Serve(ctx, request))
}

func (h *Handler) failed(err error) httpapp.Result {
	if h.log != nil {
		h.log.Error("milo_api_request_failed", "code", string(domain.Safe(err).Code))
	}
	return Failure(503)
}

// Invoke is the Lambda entry point: it reads the event and returns its response stream.
func (h *Handler) Invoke(ctx context.Context, event json.RawMessage) (io.Reader, error) {
	return NewStream(h.Respond(ctx, event)), nil
}
