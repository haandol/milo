package app

import (
	"bytes"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net"
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	// Port is the port AgentCore calls the runtime on.
	Port = 8080
	// SessionHeader carries the AgentCore session a control belongs to.
	SessionHeader = "X-Amzn-Bedrock-Agentcore-Runtime-Session-Id"
	// ControlMaxBytes bounds a control request's body.
	ControlMaxBytes = 64 * 1024
)

// The HTTP server's bounds: the whole request within ten seconds, its headers within five, and at most the
// header size a Node.js server accepts.
const (
	requestTimeout = 10 * time.Second
	headersTimeout = 5 * time.Second
	idleTimeout    = 5 * time.Second
	maxHeaderBytes = 16 * 1024
)

// Service is what the AgentCore HTTP surface serves: a session's runtime, or the development host of many.
type Service interface {
	Invoke(control contract.RuntimeControl, sessionID string) (Answer, error)
	Ping() Ping
}

// HandlerOptions configure the AgentCore HTTP surface.
type HandlerOptions struct {
	// BearerToken is the control token the development assembly requires: 32 to 1024 characters without
	// whitespace. Empty means none; production authenticates at the AgentCore IAM boundary.
	BearerToken string
}

// NewHandler returns the private AgentCore entry point: GET /ping and POST /invocations. A control is a JSON
// body of at most ControlMaxBytes with the session header; with a bearer token, its Authorization is checked
// in constant time before the body is read. Failures answer only the runtime contract's error code.
func NewHandler(service Service, options HandlerOptions) (http.Handler, error) {
	var authorization []byte
	if token := options.BearerToken; token != "" {
		if length := jsjson.DecodedLength(token); length < 32 || length > 1024 || strings.IndexFunc(token, jsjson.IsSpace) >= 0 {
			return nil, fail(contract.InvalidInput)
		}
		authorization = []byte("Bearer " + token)
	}
	return &handler{service: service, authorization: authorization}, nil
}

type handler struct {
	service       Service
	authorization []byte
}

func respond(w http.ResponseWriter, status int, body any) {
	raw, err := compact(body)
	if err != nil {
		status, raw = http.StatusServiceUnavailable, []byte(`{"version":1,"error":"internal_error"}`)
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_, _ = w.Write(raw)
}

type failureBody struct {
	Version int                   `json:"version"`
	Error   contract.RuntimeError `json:"error"`
}

func (h *handler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method == http.MethodGet && r.RequestURI == "/ping" {
		respond(w, http.StatusOK, h.service.Ping())
		return
	}
	if r.Method != http.MethodPost || r.RequestURI != "/invocations" {
		respond(w, http.StatusNotFound, failureBody{1, contract.RuntimeErrorNotFound})
		return
	}
	if h.authorization != nil {
		provided := []byte(r.Header.Get("Authorization"))
		if subtle.ConstantTimeCompare(provided, h.authorization) != 1 {
			respond(w, http.StatusUnauthorized, failureBody{1, contract.Unauthenticated})
			return
		}
	}
	answer, err := h.invoke(r)
	if err != nil {
		code := codeOf(err, contract.InternalError)
		respond(w, httpStatus(code), failureBody{1, code})
		return
	}
	respond(w, http.StatusOK, answer)
}

func (h *handler) invoke(r *http.Request) (Answer, error) {
	invalid := fail(contract.InvalidInput)
	sessions := r.Header.Values(SessionHeader)
	if len(sessions) == 0 {
		return nil, invalid
	}
	mediaType, _, _ := strings.Cut(r.Header.Get("Content-Type"), ";")
	if strings.ToLower(strings.TrimSpace(mediaType)) != "application/json" {
		return nil, invalid
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, ControlMaxBytes+1))
	if len(body) > ControlMaxBytes {
		return nil, invalid
	}
	if err != nil {
		return nil, err
	}
	// A UTF-8 decoder refuses malformed text and drops a leading byte order mark before the JSON is read.
	if !utf8.Valid(body) {
		return nil, invalid
	}
	body = bytes.TrimPrefix(body, []byte("\xef\xbb\xbf"))
	if !json.Valid(body) {
		return nil, invalid
	}
	var control contract.RuntimeControl
	if contract.Decode("runtimeControl", body, &control) != nil {
		return nil, invalid
	}
	return h.service.Invoke(control, strings.Join(sessions, ", "))
}

// Server is the AgentCore HTTP surface listening on its address.
type Server struct {
	server   *http.Server
	listener net.Listener
}

// Listen serves service's AgentCore HTTP surface on address, such as "0.0.0.0:8080".
func Listen(service Service, address string, options HandlerOptions) (*Server, error) {
	handler, err := NewHandler(service, options)
	if err != nil {
		return nil, err
	}
	listener, err := net.Listen("tcp", address)
	if err != nil {
		return nil, err
	}
	server := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: headersTimeout,
		ReadTimeout:       requestTimeout,
		IdleTimeout:       idleTimeout,
		MaxHeaderBytes:    maxHeaderBytes,
		// Connection errors are never logged: they may echo what a client sent.
		ErrorLog: log.New(io.Discard, "", 0),
	}
	go func() {
		if err := server.Serve(listener); err != nil && !errors.Is(err, http.ErrServerClosed) {
			_ = listener.Close()
		}
	}()
	return &Server{server: server, listener: listener}, nil
}

// Addr is the address the server listens on.
func (s *Server) Addr() net.Addr { return s.listener.Addr() }

// Close drops every connection and stops listening.
func (s *Server) Close() error { return s.server.Close() }
