package codexappserver

import (
	"bytes"
	"encoding/json"
	"math"
	"strconv"
	"sync"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// messageMaxBytes bounds one protocol message; a longer line is a protocol violation and ends the session.
const messageMaxBytes = 16 * 1024 * 1024

// Error is an app-server session the runtime could not use, with the runtime contract's error code. Its
// message is the code alone: error text from the server never leaves the runtime.
type Error struct {
	Code contract.RuntimeError
	Err  error
}

func (e *Error) Error() string { return string(e.Code) }

// Unwrap returns the cause, for errors.Is and errors.As; it is never meant for logs.
func (e *Error) Unwrap() error { return e.Err }

func toolUnavailable() error { return &Error{Code: contract.ToolUnavailable} }

// rpcError is a JSON-RPC error object.
type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

// reply answers a server request: a result, or an error when err is set.
type reply struct {
	result any
	err    *rpcError
}

var unsupportedMethod = reply{err: &rpcError{Code: -32601, Message: "Method not supported."}}

// response settles one pending request.
type response struct {
	result any
	err    error
}

// connection is newline-delimited JSON-RPC over a session's standard streams. receive takes the session's
// output; its calls must not overlap and must never happen inside Session.Write.
type connection struct {
	readTimeout    time.Duration
	onActivity     func()
	onNotification func(method string, params map[string]any)
	onRequest      func(method string, params map[string]any) reply

	// partial is the start of a line whose end has not arrived; only receive touches it.
	partial []byte

	mu       sync.Mutex
	session  Session
	next     int
	closed   bool
	violated bool
	pending  map[int]chan response
}

func newConnection(readTimeout time.Duration) *connection {
	return &connection{
		readTimeout:    readTimeout,
		onActivity:     func() {},
		onNotification: func(string, map[string]any) {},
		onRequest:      func(string, map[string]any) reply { return unsupportedMethod },
		next:           1,
		pending:        map[int]chan response{},
	}
}

func (c *connection) attach(session Session) {
	c.mu.Lock()
	c.session = session
	c.mu.Unlock()
}

// overflowed reports whether the server broke the message bound.
func (c *connection) overflowed() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.violated
}

func (c *connection) receive(chunk []byte) {
	c.onActivity()
	start := 0
	for {
		end := bytes.IndexByte(chunk[start:], '\n')
		if end == -1 {
			break
		}
		end += start
		line := append(c.partial, chunk[start:end]...)
		c.partial = nil
		start = end + 1
		if len(line) > messageMaxBytes {
			c.violate()
		} else {
			c.dispatch(line)
		}
	}
	if start < len(chunk) {
		c.partial = append(c.partial, chunk[start:]...)
		if len(c.partial) > messageMaxBytes {
			c.violate()
		}
	}
}

// request sends a request and waits, at most timeout, for its response. A refused, unanswered or
// unanswerable request is tool_unavailable.
func (c *connection) request(method string, params any, timeout time.Duration) (any, error) {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return nil, toolUnavailable()
	}
	id := c.next
	c.next++
	settled := make(chan response, 1)
	c.pending[id] = settled
	c.mu.Unlock()
	c.send(outgoingRequest{ID: id, Method: method, Params: params})
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case r := <-settled:
		return r.result, r.err
	case <-timer.C:
		c.mu.Lock()
		delete(c.pending, id)
		c.mu.Unlock()
		return nil, toolUnavailable()
	}
}

func (c *connection) requestDefault(method string, params any) (any, error) {
	return c.request(method, params, c.readTimeout)
}

func (c *connection) notify(method string) { c.send(outgoingNotification{Method: method}) }

// close refuses every pending and later request; nothing more is sent.
func (c *connection) close() {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.closed = true
	for id, waiter := range c.pending {
		waiter <- response{err: toolUnavailable()}
		delete(c.pending, id)
	}
}

func (c *connection) violate() {
	c.mu.Lock()
	c.violated = true
	session := c.session
	c.mu.Unlock()
	c.partial = nil
	c.close()
	if session != nil {
		session.Stop()
	}
}

type outgoingRequest struct {
	ID     int    `json:"id"`
	Method string `json:"method"`
	Params any    `json:"params"`
}

type outgoingNotification struct {
	Method string `json:"method"`
}

type outgoingReply struct {
	ID     any       `json:"id"`
	Result any       `json:"result,omitempty"`
	Error  *rpcError `json:"error,omitempty"`
}

// send writes one message unless the connection is closed. The write happens outside the lock, so a
// session may deliver output from inside Write's caller without deadlocking a pending request.
func (c *connection) send(message any) {
	c.mu.Lock()
	session := c.session
	closed := c.closed
	c.mu.Unlock()
	if closed || session == nil {
		return
	}
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	if encoder.Encode(message) != nil {
		return
	}
	session.Write(buffer.String())
}

func (c *connection) dispatch(line []byte) {
	message, ok := decode(line)
	if !ok {
		return
	}
	object, ok := message.(map[string]any)
	if !ok {
		return
	}
	id := object["id"]
	fields, ok := object["params"].(map[string]any)
	if !ok {
		// An absent or non-object value has no fields; an array has none a message names either.
		fields = map[string]any{}
	}
	if method, ok := object["method"].(string); ok {
		switch id.(type) {
		case string, json.Number:
			answer := c.answer(method, fields)
			c.send(outgoingReply{ID: echo(id), Result: answer.result, Error: answer.err})
		default:
			c.onNotification(method, fields)
		}
		return
	}
	number, ok := id.(json.Number)
	if !ok {
		return
	}
	value, err := strconv.ParseFloat(string(number), 64)
	if err != nil || value != math.Trunc(value) || math.Abs(value) > math.MaxInt32 {
		return
	}
	c.mu.Lock()
	waiter, found := c.pending[int(value)]
	delete(c.pending, int(value))
	c.mu.Unlock()
	if !found {
		return
	}
	// Error text from the server never leaves the runtime.
	if _, failed := object["error"]; failed {
		waiter <- response{err: toolUnavailable()}
	} else {
		waiter <- response{result: object["result"]}
	}
}

// answer runs the request handler; a handler that fails answers an internal error.
func (c *connection) answer(method string, params map[string]any) (answer reply) {
	defer func() {
		if recover() != nil {
			answer = reply{err: &rpcError{Code: -32603, Message: "Request failed."}}
		}
	}()
	return c.onRequest(method, params)
}

// echo is a request ID as JSON.stringify writes back what JSON.parse read: a number as the double it reads
// as, and one beyond a double's range as null.
func echo(id any) any {
	number, ok := id.(json.Number)
	if !ok {
		return id
	}
	value, err := strconv.ParseFloat(string(number), 64)
	if err != nil || math.IsInf(value, 0) {
		return nil
	}
	return value
}

// decode parses one JSON message; numbers stay exact, so a number too large for a double is no error.
func decode(line []byte) (any, bool) {
	if !json.Valid(line) {
		return nil, false
	}
	decoder := json.NewDecoder(bytes.NewReader(line))
	decoder.UseNumber()
	var value any
	if decoder.Decode(&value) != nil {
		return nil, false
	}
	return value, true
}

// field follows a path of object properties; it is nil where the value is no object or lacks the property.
func field(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(map[string]any)
		if !ok {
			return nil
		}
		value = object[key]
	}
	return value
}

// isObject is whether JavaScript treats a JSON value as an object: an object or an array.
func isObject(value any) bool {
	switch value.(type) {
	case map[string]any, []any:
		return true
	}
	return false
}
