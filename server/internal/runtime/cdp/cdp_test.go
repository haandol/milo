package cdp_test

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/runtime/cdp"
)

// hang bounds how long a test waits for something that must happen, so a defect fails instead of hanging; no
// test judges timing by it.
const hang = 10 * time.Second

// sent is a request as the browser receives it.
type sent struct {
	ID        int64           `json:"id"`
	Method    string          `json:"method"`
	Params    json.RawMessage `json:"params"`
	SessionID string          `json:"sessionId"`
}

// browser is the browser's side of the two pipes: it reads the connection's requests and writes its replies
// and events.
type browser struct {
	conn     *cdp.Conn
	requests *bufio.Reader
	in       *io.PipeReader
	out      *io.PipeWriter
}

func open(t *testing.T, maxMessage int) *browser {
	t.Helper()
	requestsR, requestsW := io.Pipe()
	repliesR, repliesW := io.Pipe()
	b := &browser{
		conn:     cdp.Open(requestsW, repliesR, maxMessage),
		requests: bufio.NewReader(requestsR),
		in:       requestsR,
		out:      repliesW,
	}
	t.Cleanup(func() {
		_ = b.conn.Close()
		_ = repliesW.Close()
		_ = requestsR.Close()
	})
	return b
}

// next reads the next request the connection wrote.
func (b *browser) next(t *testing.T) sent {
	t.Helper()
	type read struct {
		raw []byte
		err error
	}
	got := make(chan read, 1)
	go func() {
		raw, err := b.requests.ReadBytes(0)
		got <- read{raw, err}
	}()
	select {
	case r := <-got:
		if r.err != nil {
			t.Fatalf("reading a request: %v", r.err)
		}
		var req sent
		if err := json.Unmarshal(bytes.TrimSuffix(r.raw, []byte{0}), &req); err != nil {
			t.Fatalf("a request is not JSON: %q", r.raw)
		}
		return req
	case <-time.After(hang):
		t.Fatal("no request came")
		return sent{}
	}
}

// send writes raw as the browser's output, as given.
func (b *browser) send(raw string) error {
	_, err := io.WriteString(b.out, raw)
	return err
}

// message writes one NUL-terminated message.
func (b *browser) message(t *testing.T, raw string) {
	t.Helper()
	if err := b.send(raw + "\x00"); err != nil {
		t.Fatalf("writing a message: %v", err)
	}
}

func (b *browser) reply(t *testing.T, id int64, result string) {
	t.Helper()
	b.message(t, fmt.Sprintf(`{"id":%d,"result":%s}`, id, result))
}

func (b *browser) event(t *testing.T, session, method, params string) {
	t.Helper()
	if session == "" {
		b.message(t, fmt.Sprintf(`{"method":%q,"params":%s}`, method, params))
		return
	}
	b.message(t, fmt.Sprintf(`{"method":%q,"params":%s,"sessionId":%q}`, method, params, session))
}

// settle makes the connection read everything written before it: a reply is read after every earlier message.
func (b *browser) settle(t *testing.T) {
	t.Helper()
	done := callAsync(b.conn, context.Background(), "", "Settle.fence", nil, nil)
	b.reply(t, b.next(t).ID, `{}`)
	if err := receive(t, done); err != nil {
		t.Fatalf("settling: %v", err)
	}
}

func callAsync(c *cdp.Conn, ctx context.Context, session, method string, params, result any) <-chan error {
	done := make(chan error, 1)
	go func() { done <- c.Call(ctx, session, method, params, result) }()
	return done
}

func receive[T any](t *testing.T, ch <-chan T) T {
	t.Helper()
	select {
	case v := <-ch:
		return v
	case <-time.After(hang):
		t.Fatal("nothing came")
		var zero T
		return zero
	}
}

type value struct {
	V string `json:"v"`
}

func TestCallsGetTheReplyOfTheirOwnRequestWhateverTheReplyOrder(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	var first, second value
	firstDone := callAsync(b.conn, context.Background(), "", "Browser.first", map[string]int{"n": 1}, &first)
	one := b.next(t)
	secondDone := callAsync(b.conn, context.Background(), "S1", "Page.second", nil, &second)
	two := b.next(t)

	if one.ID == two.ID {
		t.Fatalf("two requests share id %d", one.ID)
	}
	if one.Method != "Browser.first" || one.SessionID != "" || string(one.Params) != `{"n":1}` {
		t.Fatalf("first request = %+v", one)
	}
	if two.Method != "Page.second" || two.SessionID != "S1" {
		t.Fatalf("second request = %+v", two)
	}

	b.reply(t, two.ID, `{"v":"second"}`)
	b.reply(t, one.ID, `{"v":"first"}`)
	if err := receive(t, firstDone); err != nil || first.V != "first" {
		t.Fatalf("first call = %q, %v", first.V, err)
	}
	if err := receive(t, secondDone); err != nil || second.V != "second" {
		t.Fatalf("second call = %q, %v", second.V, err)
	}
}

func TestAnErrorReplyIsAnErrorThatKeepsTheBrowserTextOutOfItsMessage(t *testing.T) {
	t.Parallel()
	b := open(t, 0)

	done := callAsync(b.conn, context.Background(), "S", "DOM.focus", nil, nil)
	b.message(t, fmt.Sprintf(`{"id":%d,"error":{"code":-32000,"message":"Element is not focusable"},"sessionId":"S"}`, b.next(t).ID))
	err := receive(t, done)
	var browserErr *cdp.Error
	if !errors.As(err, &browserErr) || browserErr.Code != -32000 || browserErr.Message != "Element is not focusable" {
		t.Fatalf("error reply = %#v", err)
	}
	if strings.Contains(err.Error(), "focusable") {
		t.Fatalf("the error's message carries the browser's text: %q", err.Error())
	}

	done = callAsync(b.conn, context.Background(), "", "Browser.x", nil, nil)
	b.message(t, fmt.Sprintf(`{"id":%d,"error":"not an object"}`, b.next(t).ID))
	if err := receive(t, done); !errors.As(err, &browserErr) {
		t.Fatalf("an error reply without detail = %v, want an error reply", err)
	}
}

func TestAResultOfAnotherShapeIsMalformed(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	var out value
	done := callAsync(b.conn, context.Background(), "", "Browser.x", nil, &out)
	b.reply(t, b.next(t).ID, `{"v":7}`)
	if err := receive(t, done); !errors.Is(err, cdp.ErrMalformed) {
		t.Fatalf("result of another shape = %v, want ErrMalformed", err)
	}
}

func TestACallEndsWithItsContextAndItsLateReplyIsIgnored(t *testing.T) {
	t.Parallel()
	b := open(t, 0)

	past, cancelPast := context.WithDeadline(context.Background(), time.Unix(0, 0))
	defer cancelPast()
	if err := b.conn.Call(past, "", "Browser.x", nil, nil); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("call past its deadline = %v", err)
	}

	ctx, cancel := context.WithCancel(context.Background())
	done := callAsync(b.conn, ctx, "", "Browser.slow", nil, nil)
	slow := b.next(t)
	cancel()
	if err := receive(t, done); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancelled call = %v", err)
	}

	var out value
	done = callAsync(b.conn, context.Background(), "", "Browser.next", nil, &out)
	next := b.next(t)
	b.reply(t, slow.ID, `{"v":"late"}`)
	b.reply(t, next.ID, `{"v":"next"}`)
	if err := receive(t, done); err != nil || out.V != "next" {
		t.Fatalf("call after a cancelled one = %q, %v", out.V, err)
	}
}

func TestTheEndOfThePipeClosesTheConnectionAndDropsAnUnterminatedMessage(t *testing.T) {
	t.Parallel()
	b := open(t, 0)

	done := callAsync(b.conn, context.Background(), "", "Browser.x", nil, nil)
	req := b.next(t)
	if err := b.send(fmt.Sprintf(`{"id":%d,"result":{}}`, req.ID)); err != nil {
		t.Fatal(err)
	}
	_ = b.out.Close()
	if err := receive(t, done); !errors.Is(err, cdp.ErrClosed) {
		t.Fatalf("call answered only by an unterminated message = %v, want ErrClosed", err)
	}
	if err := b.conn.Call(context.Background(), "", "Browser.y", nil, nil); !errors.Is(err, cdp.ErrClosed) {
		t.Fatalf("call after the end = %v, want ErrClosed", err)
	}
	if _, err := b.conn.Wait(context.Background(), "", "Page.loadEventFired", nil); !errors.Is(err, cdp.ErrClosed) {
		t.Fatalf("wait after the end = %v, want ErrClosed", err)
	}
}

func TestAMessageOverTheBoundClosesTheConnection(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name  string
		bound int
	}{
		{"within the read buffer", 64},
		{"across reads", 100 << 10},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			b := open(t, c.bound)

			var out value
			done := callAsync(b.conn, context.Background(), "", "Browser.full", nil, &out)
			head := fmt.Sprintf(`{"id":%d,"result":{"v":"`, b.next(t).ID)
			tail := `"}}`
			fill := strings.Repeat("x", c.bound-len(head)-len(tail))
			b.message(t, head+fill+tail)
			if err := receive(t, done); err != nil || out.V != fill {
				t.Fatalf("a message of exactly the bound was not delivered: %v", err)
			}

			done = callAsync(b.conn, context.Background(), "", "Browser.over", nil, nil)
			head = fmt.Sprintf(`{"id":%d,"result":{"v":"`, b.next(t).ID)
			// The message never ends; the connection stops reading once it passes the bound, so the write fails.
			_ = b.send(head + strings.Repeat("x", 2*c.bound))
			if err := receive(t, done); !errors.Is(err, cdp.ErrOversized) {
				t.Fatalf("call answered by a message over the bound = %v, want ErrOversized", err)
			}
			if err := b.conn.Call(context.Background(), "", "Browser.after", nil, nil); !errors.Is(err, cdp.ErrOversized) {
				t.Fatalf("call after an oversized message = %v, want ErrOversized", err)
			}
		})
	}
}

func TestRepliesToNoPendingCallAndBytesThatAreNotJSONAreIgnored(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	var out value
	done := callAsync(b.conn, context.Background(), "", "Browser.x", nil, &out)
	id := b.next(t).ID
	for _, junk := range []string{
		"not json",
		"",
		"\xff\xfe",
		`[1,2,3]`,
		`null`,
		`"text"`,
		`{"id":`,
		fmt.Sprintf(`{"id":%d,"result":{"v":"wrong"}}`, id+1000),
		fmt.Sprintf(`{"id":"%d","result":{"v":"string id"}}`, id),
		fmt.Sprintf(`{"id":%d.5,"result":{"v":"fraction id"}}`, id),
		`{"method":"","params":{}}`,
		`{"params":{"v":"no method"}}`,
	} {
		b.message(t, junk)
	}
	b.reply(t, id, `{"v":"right"}`)
	if err := receive(t, done); err != nil || out.V != "right" {
		t.Fatalf("call after junk = %q, %v", out.V, err)
	}
}

func TestWaitReturnsAnEventThatCameBeforeOrAfterItOnce(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	b.event(t, "", "Target.targetCreated", `{"n":1}`)
	b.event(t, "", "Target.targetCreated", `{"n":2}`)
	b.settle(t)

	second := func(params json.RawMessage) bool { return string(params) == `{"n":2}` }
	got, err := b.conn.Wait(context.Background(), "", "Target.targetCreated", second)
	if err != nil || string(got) != `{"n":2}` {
		t.Fatalf("matching buffered event = %s, %v", got, err)
	}
	got, err = b.conn.Wait(context.Background(), "", "Target.targetCreated", nil)
	if err != nil || string(got) != `{"n":1}` {
		t.Fatalf("remaining buffered event = %s, %v", got, err)
	}

	type waited struct {
		params json.RawMessage
		err    error
	}
	later := make(chan waited, 1)
	go func() {
		params, err := b.conn.Wait(context.Background(), "", "Target.targetCreated", nil)
		later <- waited{params, err}
	}()
	b.event(t, "", "Target.targetDestroyed", `{"n":3}`)
	b.event(t, "", "Target.targetCreated", `{"n":4}`)
	if w := receive(t, later); w.err != nil || string(w.params) != `{"n":4}` {
		t.Fatalf("event after the wait = %s, %v", w.params, w.err)
	}

	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := b.conn.Wait(cancelled, "", "Target.targetCreated", nil); !errors.Is(err, context.Canceled) {
		t.Fatalf("wait for an event already taken = %v, want the context's error", err)
	}
}

func TestEventsStayInTheirSessionAndOnlyNamedSessionsKeepThem(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()

	attached := make(chan string, 1)
	go func() {
		session, _ := b.conn.Attach(context.Background(), "T1")
		attached <- session
	}()
	req := b.next(t)
	b.reply(t, req.ID, `{"sessionId":"S1"}`)
	// The new session's first event comes right after the reply, before the caller can name the session.
	b.event(t, "S1", "Page.lifecycleEvent", `{"name":"init"}`)
	b.event(t, "S2", "Page.lifecycleEvent", `{"name":"other session"}`)
	b.event(t, "", "Page.lifecycleEvent", `{"name":"browser"}`)
	if session := receive(t, attached); session != "S1" {
		t.Fatalf("attached session = %q", session)
	}
	b.settle(t)

	got, err := b.conn.Wait(cancelled, "S1", "Page.lifecycleEvent", nil)
	if err != nil || string(got) != `{"name":"init"}` {
		t.Fatalf("first event of the new session = %s, %v", got, err)
	}
	if got, err := b.conn.Wait(cancelled, "S1", "Page.lifecycleEvent", nil); err == nil {
		t.Fatalf("the session got another session's event: %s", got)
	}
	if got, err := b.conn.Wait(cancelled, "S2", "Page.lifecycleEvent", nil); err == nil {
		t.Fatalf("an event of a session nobody named was kept: %s", got)
	}

	// S2 is named now, so its events are kept from here on.
	b.event(t, "S2", "Page.lifecycleEvent", `{"name":"named"}`)
	b.settle(t)
	if got, err := b.conn.Wait(cancelled, "S2", "Page.lifecycleEvent", nil); err != nil || string(got) != `{"name":"named"}` {
		t.Fatalf("event of a named session = %s, %v", got, err)
	}
	if got, err := b.conn.Wait(cancelled, "", "Page.lifecycleEvent", nil); err != nil || string(got) != `{"name":"browser"}` {
		t.Fatalf("browser event = %s, %v", got, err)
	}
}

// drain takes every buffered event of method in session, in order.
func drain(t *testing.T, c *cdp.Conn, session, method string) []string {
	t.Helper()
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	var got []string
	for {
		params, err := c.Wait(cancelled, session, method, nil)
		if err != nil {
			return got
		}
		got = append(got, string(params))
	}
}

func TestASessionKeepsOnlyItsNewestEvents(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	extra := 10
	for n := range cdp.EventBuffer + extra {
		b.event(t, "", "Network.dataReceived", fmt.Sprintf(`{"n":%d}`, n))
	}
	b.settle(t)
	got := drain(t, b.conn, "", "Network.dataReceived")
	if len(got) != cdp.EventBuffer {
		t.Fatalf("kept %d events, want %d", len(got), cdp.EventBuffer)
	}
	if got[0] != fmt.Sprintf(`{"n":%d}`, extra) || got[len(got)-1] != fmt.Sprintf(`{"n":%d}`, cdp.EventBuffer+extra-1) {
		t.Fatalf("kept events from %s to %s, want the newest", got[0], got[len(got)-1])
	}

	bound := 1024
	small := open(t, bound)
	params := func(n int) string { return fmt.Sprintf(`{"n":%d,"pad":"%s"}`, n, strings.Repeat("p", 400)) }
	for n := range 5 {
		small.event(t, "", "Network.dataReceived", params(n))
	}
	small.settle(t)
	got = drain(t, small.conn, "", "Network.dataReceived")
	kept := 0
	for _, g := range got {
		kept += len(g)
	}
	if kept > bound || len(got) == 0 || got[len(got)-1] != params(4) || got[0] == params(0) {
		t.Fatalf("kept %d bytes of events %v, want the newest within %d bytes", kept, len(got), bound)
	}
}

func TestDrainAndForgetDropBufferedEvents(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	_, _ = b.conn.Wait(cancelled, "S", "Page.x", nil) // names S

	b.event(t, "S", "Page.lifecycleEvent", `{"name":"load"}`)
	b.event(t, "S", "Page.frameNavigated", `{"n":1}`)
	b.settle(t)
	b.conn.Drain("S", "Page.lifecycleEvent")
	if got := drain(t, b.conn, "S", "Page.lifecycleEvent"); len(got) != 0 {
		t.Fatalf("drained events remain: %v", got)
	}
	if got := drain(t, b.conn, "S", "Page.frameNavigated"); len(got) != 1 {
		t.Fatalf("drain dropped another method's events: %v", got)
	}

	b.event(t, "S", "Page.frameNavigated", `{"n":2}`)
	b.settle(t)
	b.conn.Drain("S", "")
	if got := drain(t, b.conn, "S", "Page.frameNavigated"); len(got) != 0 {
		t.Fatalf("draining a session left %v", got)
	}

	b.conn.Forget("S")
	b.event(t, "S", "Page.frameNavigated", `{"n":3}`)
	b.settle(t)
	if got := drain(t, b.conn, "S", "Page.frameNavigated"); len(got) != 0 {
		t.Fatalf("a forgotten session kept %v", got)
	}
}

func TestCloseEndsCallsAndClosesBothPipes(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	done := callAsync(b.conn, context.Background(), "", "Browser.x", nil, nil)
	b.next(t)
	if err := b.conn.Close(); err != nil {
		t.Fatalf("close = %v", err)
	}
	if err := receive(t, done); !errors.Is(err, cdp.ErrClosed) {
		t.Fatalf("call in flight at close = %v, want ErrClosed", err)
	}
	if err := b.conn.Call(context.Background(), "", "Browser.y", nil, nil); !errors.Is(err, cdp.ErrClosed) {
		t.Fatalf("call after close = %v, want ErrClosed", err)
	}
	if _, err := b.requests.ReadByte(); !errors.Is(err, io.EOF) {
		t.Fatalf("the request pipe is still open: %v", err)
	}
	if err := b.send("{}\x00"); !errors.Is(err, io.ErrClosedPipe) {
		t.Fatalf("the reply pipe is still open: %v", err)
	}
	if err := b.conn.Close(); err != nil {
		t.Fatalf("second close = %v", err)
	}
}

type nopCloser struct{ io.Writer }

func (nopCloser) Close() error { return nil }

// requestSeen is a writer that tells once the connection wrote its first whole request.
type requestSeen struct {
	once sync.Once
	seen chan struct{}
}

func (r *requestSeen) Write(p []byte) (int, error) {
	if bytes.IndexByte(p, 0) >= 0 {
		r.once.Do(func() { close(r.seen) })
	}
	return len(p), nil
}

func FuzzConnNeverPanics(f *testing.F) {
	for _, seed := range []string{
		`{"id":1,"result":{"x":1}}` + "\x00",
		`{"id":1,"error":{"code":-1,"message":"m"}}` + "\x00",
		`{"id":2,"result":{"sessionId":"S"}}` + "\x00" + `{"method":"E","params":{},"sessionId":"S"}` + "\x00",
		`{"method":"E","params":{"a":[1,2]}}` + "\x00" + `{"method":"E"}` + "\x00",
		`{"id":1,"result":{"x":"not a number"}}` + "\x00",
		"\x00\x00garbage\x00{\x00",
		strings.Repeat("y", 300) + "\x00",
		`{"id":1,"result":`,
		"\xff\x00",
	} {
		f.Add([]byte(seed))
	}
	f.Fuzz(func(t *testing.T, data []byte) {
		writer := &requestSeen{seen: make(chan struct{})}
		repliesR, repliesW := io.Pipe()
		conn := cdp.Open(nopCloser{writer}, repliesR, 256)
		defer conn.Close()

		var wg sync.WaitGroup
		wg.Add(3)
		go func() {
			defer wg.Done()
			var out struct{ X int }
			_ = conn.Call(context.Background(), "", "M", map[string]int{"n": 1}, &out)
		}()
		go func() {
			defer wg.Done()
			_, _ = conn.Attach(context.Background(), "T")
		}()
		go func() {
			defer wg.Done()
			_, _ = conn.Wait(context.Background(), "", "E", func(p json.RawMessage) bool { return len(p) > 2 })
		}()
		<-writer.seen
		_, _ = repliesW.Write(data)
		_ = repliesW.Close()
		// The end of the replies ends every call and wait.
		wg.Wait()
	})
}
