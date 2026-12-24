// Package cdp is a minimal Chrome DevTools Protocol client over the browser's --remote-debugging-pipe: requests
// go to the browser as NUL-terminated JSON on one pipe and replies and events come back the same way on the
// other. Flattened sessions (Target.attachToTarget with flatten) share the one connection by their sessionId.
//
// The browser runs beside a candidate application that can write to the browser's descriptors, so every byte
// the connection reads is untrusted input. A message over the connection's bound closes it, a message that is
// not JSON or answers no pending call is dropped, events are kept only for sessions the caller named and only
// up to a bound, and no input makes the client panic. Texts the browser sends (error messages, results) are
// the browser's own output: callers must never log them.
package cdp

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"slices"
	"strconv"
	"sync"
)

// DefaultMaxMessage bounds one message the browser sends when Open is given no bound: room for a captured
// screen of the preview's largest size in base64.
const DefaultMaxMessage = 4 << 20

// EventBuffer is the most events a session keeps for a later Wait; a newer event drops the oldest one.
const EventBuffer = 256

// ErrClosed is the error of every call once the connection ended: the browser closed its pipe, a write
// failed, or the caller closed the connection.
var ErrClosed = errors.New("cdp: connection closed")

// ErrOversized is the error of every call once the browser sent a message over the connection's bound; the
// connection is closed then.
var ErrOversized = errors.New("cdp: message over its bound")

// ErrMalformed is a reply whose result does not have the shape the call reads.
var ErrMalformed = errors.New("cdp: malformed reply")

// Error is an error reply of the browser. Message is the browser's own text: keep it out of logs.
type Error struct {
	Code    int
	Message string
}

// Error names the code alone, so the browser's text never reaches a log through it.
func (e *Error) Error() string { return "cdp: browser error " + strconv.Itoa(e.Code) }

// Conn is one connection to a browser. Its methods are safe for concurrent use.
type Conn struct {
	w      io.WriteCloser
	r      io.Reader
	max    int
	writes chan []byte
	done   chan struct{}

	mu      sync.Mutex
	err     error
	next    int64
	pending map[int64]pending
	// events holds the buffered events of each tracked session; a session absent from it is untracked, and
	// its events are dropped.
	events map[string]*events
	seq    uint64
	wake   chan struct{}
}

type pending struct {
	method string
	reply  chan reply
}

type reply struct {
	result json.RawMessage
	err    *Error
}

type event struct {
	seq    uint64
	method string
	params json.RawMessage
}

type events struct {
	items []event
	bytes int
}

// Open starts a connection that writes requests to w and reads replies and events from r. maxMessage bounds
// one message read; zero or less means DefaultMaxMessage. The connection owns w and r: Close, or the end of
// the connection, closes w, and r too when it is an io.Closer.
func Open(w io.WriteCloser, r io.Reader, maxMessage int) *Conn {
	if maxMessage <= 0 {
		maxMessage = DefaultMaxMessage
	}
	c := &Conn{
		w:       w,
		r:       r,
		max:     maxMessage,
		writes:  make(chan []byte),
		done:    make(chan struct{}),
		pending: map[int64]pending{},
		events:  map[string]*events{"": {}},
		wake:    make(chan struct{}),
	}
	go c.write()
	go c.read()
	return c
}

// Close ends the connection; calls in flight and later calls return ErrClosed. It returns the error of
// closing w the first time and nil after.
func (c *Conn) Close() error { return c.shut(ErrClosed) }

// Call sends method with params to session ("" is the browser itself) and decodes the result into result,
// unless result is nil. A session a call names is tracked from then on, so its events are kept for Wait. It
// returns an *Error for an error reply, the context's error once ctx ends first, and ErrClosed or ErrOversized
// once the connection ended.
func (c *Conn) Call(ctx context.Context, session, method string, params, result any) error {
	if err := ctx.Err(); err != nil {
		return fmt.Errorf("cdp: %s: %w", method, err)
	}
	var raw json.RawMessage
	if params != nil {
		encoded, err := json.Marshal(params)
		if err != nil {
			return fmt.Errorf("cdp: %s params: %w", method, err)
		}
		raw = encoded
	}

	answer := make(chan reply, 1)
	c.mu.Lock()
	if c.err != nil {
		err := c.err
		c.mu.Unlock()
		return err
	}
	c.next++
	id := c.next
	c.pending[id] = pending{method: method, reply: answer}
	c.trackLocked(session)
	c.mu.Unlock()
	defer func() {
		c.mu.Lock()
		delete(c.pending, id)
		c.mu.Unlock()
	}()

	message, err := json.Marshal(request{ID: id, Method: method, Params: raw, SessionID: session})
	if err != nil {
		return fmt.Errorf("cdp: %s: %w", method, err)
	}
	select {
	case c.writes <- append(message, 0):
	case <-ctx.Done():
		return fmt.Errorf("cdp: %s: %w", method, ctx.Err())
	case <-c.done:
		return c.closed()
	}

	var got reply
	select {
	case got = <-answer:
	case <-ctx.Done():
		return fmt.Errorf("cdp: %s: %w", method, ctx.Err())
	case <-c.done:
		select {
		case got = <-answer:
		default:
			return c.closed()
		}
	}
	if got.err != nil {
		return got.err
	}
	if result == nil || len(got.result) == 0 {
		return nil
	}
	if err := json.Unmarshal(got.result, result); err != nil {
		return fmt.Errorf("%w: %s", ErrMalformed, method)
	}
	return nil
}

// Wait returns the parameters of the first event of method in session that match accepts (nil accepts any),
// and removes it. Events that arrived before the call count, from when the session was first tracked; Drain
// drops them when only a later event should do. match runs outside the connection's lock. It returns the
// context's error once ctx ends first, and ErrClosed or ErrOversized once the connection ended with no such
// event buffered.
func (c *Conn) Wait(ctx context.Context, session, method string, match func(json.RawMessage) bool) (json.RawMessage, error) {
	var tested uint64
	for {
		c.mu.Lock()
		buffer := c.trackLocked(session)
		var candidates []event
		for _, e := range buffer.items {
			if e.seq > tested && e.method == method {
				candidates = append(candidates, e)
			}
		}
		if n := len(buffer.items); n > 0 {
			tested = max(tested, buffer.items[n-1].seq)
		}
		wake, err := c.wake, c.err
		c.mu.Unlock()

		for _, e := range candidates {
			if (match == nil || match(e.params)) && c.take(session, e.seq) {
				return e.params, nil
			}
		}
		if err != nil {
			return nil, err
		}
		select {
		case <-ctx.Done():
			return nil, fmt.Errorf("cdp: waiting for %s: %w", method, ctx.Err())
		case <-wake:
		case <-c.done:
		}
	}
}

// Drain drops the buffered events of method in session, or all of the session's when method is empty.
func (c *Conn) Drain(session, method string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	buffer, ok := c.events[session]
	if !ok {
		return
	}
	kept := buffer.items[:0]
	bytes := 0
	for _, e := range buffer.items {
		if method != "" && e.method != method {
			kept = append(kept, e)
			bytes += len(e.params)
		}
	}
	clear(buffer.items[len(kept):])
	buffer.items, buffer.bytes = kept, bytes
}

// Forget stops keeping the events of session and drops those it holds, for a session whose target is gone. A
// later call that names it tracks it again.
func (c *Conn) Forget(session string) {
	if session == "" {
		c.Drain("", "")
		return
	}
	c.mu.Lock()
	delete(c.events, session)
	c.mu.Unlock()
}

type request struct {
	ID        int64           `json:"id"`
	Method    string          `json:"method"`
	Params    json.RawMessage `json:"params,omitempty"`
	SessionID string          `json:"sessionId,omitempty"`
}

type incoming struct {
	ID        *int64          `json:"id"`
	Method    string          `json:"method"`
	Params    json.RawMessage `json:"params"`
	SessionID string          `json:"sessionId"`
	Result    json.RawMessage `json:"result"`
	Error     json.RawMessage `json:"error"`
}

func (c *Conn) write() {
	for {
		select {
		case message := <-c.writes:
			if _, err := c.w.Write(message); err != nil {
				c.shut(ErrClosed)
				return
			}
		case <-c.done:
			return
		}
	}
}

func (c *Conn) read() {
	// A buffer no larger than the bound past one byte makes an unterminated message fill it, so the bound holds
	// whether or not the message ever ends.
	reader := bufio.NewReaderSize(c.r, min(64<<10, c.max+1))
	var partial []byte
	for {
		chunk, err := reader.ReadSlice(0)
		switch {
		case err == nil:
			body := chunk[:len(chunk)-1]
			if len(partial)+len(body) > c.max {
				c.shut(ErrOversized)
				return
			}
			if len(partial) > 0 {
				partial = append(partial, body...)
				body = partial
			}
			c.dispatch(body)
			partial = partial[:0]
		case errors.Is(err, bufio.ErrBufferFull):
			if len(partial)+len(chunk) > c.max {
				c.shut(ErrOversized)
				return
			}
			partial = append(partial, chunk...)
		default:
			// The end of the pipe, or a read error: a message the browser left unterminated is dropped.
			c.shut(ErrClosed)
			return
		}
		select {
		case <-c.done:
			return
		default:
		}
	}
}

// dispatch hands one message to the call it answers or to its session's events; a message that is not JSON,
// answers no pending call, or names an untracked session is dropped.
func (c *Conn) dispatch(message []byte) {
	var in incoming
	if json.Unmarshal(message, &in) != nil {
		return
	}
	if in.ID != nil {
		c.answer(*in.ID, in)
		return
	}
	if in.Method == "" {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	buffer, ok := c.events[in.SessionID]
	if !ok {
		return
	}
	c.seq++
	buffer.items = append(buffer.items, event{seq: c.seq, method: in.Method, params: in.Params})
	buffer.bytes += len(in.Params)
	drop := 0
	for len(buffer.items)-drop > EventBuffer || (buffer.bytes > c.max && drop < len(buffer.items)) {
		buffer.bytes -= len(buffer.items[drop].params)
		drop++
	}
	if drop > 0 {
		clear(buffer.items[:drop])
		buffer.items = buffer.items[drop:]
	}
	close(c.wake)
	c.wake = make(chan struct{})
}

func (c *Conn) answer(id int64, in incoming) {
	c.mu.Lock()
	defer c.mu.Unlock()
	call, ok := c.pending[id]
	if !ok {
		return
	}
	delete(c.pending, id)
	var got reply
	if len(in.Error) > 0 && string(in.Error) != "null" {
		var e struct {
			Code    int    `json:"code"`
			Message string `json:"message"`
		}
		// An error reply whose detail does not decode is still an error reply, with no detail.
		_ = json.Unmarshal(in.Error, &e)
		got.err = &Error{Code: e.Code, Message: e.Message}
	} else {
		got.result = in.Result
		if call.method == "Target.attachToTarget" {
			// Track the new session before reading on, so none of its first events are dropped.
			var attached struct {
				SessionID string `json:"sessionId"`
			}
			if json.Unmarshal(in.Result, &attached) == nil && attached.SessionID != "" {
				c.trackLocked(attached.SessionID)
			}
		}
	}
	call.reply <- got
}

// trackLocked returns session's event buffer, tracking it first when it is new. c.mu must be held.
func (c *Conn) trackLocked(session string) *events {
	buffer, ok := c.events[session]
	if !ok {
		buffer = &events{}
		c.events[session] = buffer
	}
	return buffer
}

// take removes the event seq of session and reports whether it was still there.
func (c *Conn) take(session string, seq uint64) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	buffer, ok := c.events[session]
	if !ok {
		return false
	}
	for i, e := range buffer.items {
		if e.seq == seq {
			buffer.bytes -= len(e.params)
			buffer.items = slices.Delete(buffer.items, i, i+1)
			return true
		}
	}
	return false
}

func (c *Conn) closed() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.err
}

// shut ends the connection with err the first time it is called, and returns the error of closing w then.
func (c *Conn) shut(err error) error {
	c.mu.Lock()
	if c.err != nil {
		c.mu.Unlock()
		return nil
	}
	c.err = err
	close(c.done)
	c.mu.Unlock()
	closeErr := c.w.Close()
	if closer, ok := c.r.(io.Closer); ok {
		_ = closer.Close()
	}
	return closeErr
}
