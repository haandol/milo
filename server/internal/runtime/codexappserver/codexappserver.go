// Package codexappserver drives `codex app-server` (the release contract.CodexVersion pins): newline-delimited JSON-RPC over the
// process's standard streams.
//
// The protocol facts it relies on: `initialize` then the `initialized` notification, `thread/start` (`cwd`,
// `ephemeral`, `approvalPolicy`) answering `thread.id`, `turn/start` (`threadId`, text `input`,
// `outputSchema`) answering `turn.id`, `turn/interrupt`, and the notifications `turn/started`,
// `item/completed` (`agentMessage` text), `turn/completed` (`turn.status`), `thread/tokenUsage/updated`
// (absolute `tokenUsage.total`) and `account/rateLimits/updated`. Server requests for approvals and user
// input are always refused; dynamic tool calls receive a failure result. Error text from the server never
// leaves the runtime: every protocol failure is tool_unavailable.
package codexappserver

import (
	"context"
	"fmt"
	"sync"
	"time"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/codexoutput"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

// StartupTimeout is how long the startup handshake (`initialize`, `thread/start`) may wait even when the
// configured response wait is shorter: a fresh AgentCore session can page in the Codex binary lazily on its
// first start, which the later requests of the same session no longer pay.
const StartupTimeout = 30 * time.Second

// gracefulExit is how long a server that read the end of its input has to exit on its own before it is
// stopped.
const gracefulExit = 2 * time.Second

const unsupportedTool = "This tool is not available in this session."

// Session is a started app-server process whose input stays open. *process.Handle implements it; a sandbox
// launcher returns one started under its own command, arguments and environment.
type Session interface {
	// Pid is the process leader, whose tree is stopped while trusted checks run; zero means the session has
	// no process of its own to stop.
	Pid() int
	// Write writes to the process's input without waiting; it reports false once the input is closed.
	Write(data string) bool
	// End closes the process's input.
	End()
	// Stop stops the process group; Wait returns once termination is confirmed or the window passed.
	Stop()
	// Wait returns how the process ended once it and its group are gone, or the termination window passed.
	Wait() process.Result
}

// Opener starts the app-server session. Its standard output must go to onStdout from the first byte, one
// chunk at a time and never from inside Session.Write. The context is the conversation's: a session started
// under it is stopped as aborted when it ends.
type Opener func(ctx context.Context, onStdout func(chunk []byte)) (Session, error)

var clientInfo = map[string]any{"name": "milo-runner", "title": nil, "version": "1"}

func initializeParams() map[string]any {
	return map[string]any{"clientInfo": clientInfo, "capabilities": map[string]any{"experimentalApi": false}}
}

type threadStartParams struct {
	Cwd            string `json:"cwd"`
	Ephemeral      bool   `json:"ephemeral"`
	ApprovalPolicy string `json:"approvalPolicy"`
}

var threadStart = threadStartParams{Cwd: "/workspace", Ephemeral: true, ApprovalPolicy: "never"}

type textInput struct {
	Type         string `json:"type"`
	Text         string `json:"text"`
	TextElements []any  `json:"text_elements"`
}

type turnStartParams struct {
	ThreadID     string      `json:"threadId"`
	Input        []textInput `json:"input"`
	OutputSchema any         `json:"outputSchema,omitempty"`
}

type turnInterruptParams struct {
	ThreadID string `json:"threadId"`
	TurnID   string `json:"turnId"`
}

// Turn is one completed turn handed to Options.AfterTurn.
type Turn struct {
	// Number is 1 for the first turn of the session.
	Number int
	// Text is the turn's final answer text.
	Text string
	// Last means no further turn may follow, whatever AfterTurn answers.
	Last bool
}

// Options are one conversation's input, limits and callbacks.
type Options struct {
	Open Opener
	// Prompt is the first turn's input.
	Prompt string
	// OutputSchema constrains each turn's final answer; nil sends none.
	OutputSchema any
	MaxTurns     int
	// Watch receives how long a turn in progress has had the server write nothing, for the conductor step
	// to judge a stall by; a stall it orders ends the turn as stalled. No turn is timed for a stall here.
	// Nil watches nothing.
	Watch *watch.Watch
	// ReadTimeout is how long every request waits for its response. The startup handshake waits at least
	// StartupTimeout, within the deadline.
	ReadTimeout time.Duration
	// Deadline is the time after which no turn starts.
	Deadline time.Time
	// AfterTurn is called after each completed turn while every process of the session is stopped, so
	// trusted checks see a tree nothing else can touch. It returns the next turn's input, or more=false to
	// end the session; an error ends the session and is returned once the session is confirmed gone.
	AfterTurn func(ctx context.Context, turn Turn) (next string, more bool, err error)
	// OnUsage receives the usage known so far whenever it changes: nil until the first token report of the
	// thread. A caller keeps it for a round that ends with an error before the conversation returns. It is
	// called synchronously from the session's output and must return promptly.
	OnUsage func(usage *contract.RuntimeWorkResultUsage)
	// Now is the clock rate limits are observed with; nil means time.Now.
	Now func() time.Time
}

// Conversation is how a conversation ended. Its process result never carries output: Stdout and Stderr
// stay empty.
type Conversation struct {
	process.Result
	// Text is the final answer of the last completed turn, or empty.
	Text string
	// Usage is the thread's absolute totals, each report counted once, with the turns started; nil when the
	// server reported none.
	Usage      *contract.RuntimeWorkResultUsage
	RateLimits *contract.RuntimeWorkResultRateLimits
	// Turns is the number of turns started on the thread.
	Turns int
	// InputRequested means the last turn asked for user input or an approval and was ended without either.
	InputRequested bool
	// Reviewed means AfterTurn ran for the last turn.
	Reviewed bool
}

type message struct {
	text  string
	final bool
}

// turnState is the turn in progress; the conversation's lock guards it.
type turnState struct {
	id             string
	started        bool
	done           bool
	status         any
	items          any
	inputRequested bool
	messages       map[string][]message
}

// conversation is the state the session's output and the turn loop share.
type conversation struct {
	opts Options
	conn *connection

	mu             sync.Mutex
	exit           *process.Result
	threadID       string
	threadStarted  bool
	counted        *codexoutput.ThreadTokenTotals
	rateLimits     *contract.RuntimeWorkResultRateLimits
	turns          int
	stalled        bool
	current        *turnState
	finished       map[string]bool
	unwatch        func()
	wakeUp         chan struct{}
	exited         chan struct{}
	inputRequested bool
}

func (c *conversation) wake() {
	select {
	case c.wakeUp <- struct{}{}:
	default:
	}
}

// ended reports whether the session's end was observed; the caller holds the lock.
func (c *conversation) ended() bool { return c.exit != nil }

// sameThread is JavaScript's `params.threadId === threadId`: before the thread started, only a message
// without a thread matches.
func (c *conversation) sameThread(params map[string]any) bool {
	value, present := params["threadId"]
	if !c.threadStarted {
		return !present
	}
	id, ok := value.(string)
	return ok && id == c.threadID
}

// usage is what the thread used so far; the caller holds the lock.
func (c *conversation) usage() *contract.RuntimeWorkResultUsage {
	if c.counted == nil {
		return nil
	}
	total := c.counted.TotalTokens
	turns := int64(c.turns)
	return &contract.RuntimeWorkResultUsage{
		InputTokens:  c.counted.InputTokens,
		OutputTokens: c.counted.OutputTokens,
		TotalTokens:  &total,
		Turns:        &turns,
		// The cached part of the input, when the thread reported one.
		CachedInputTokens: copied(c.counted.CachedInputTokens),
	}
}

func copied(value *int64) *int64 {
	if value == nil {
		return nil
	}
	v := *value
	return &v
}

func (c *conversation) reportUsage() {
	if c.opts.OnUsage != nil {
		c.opts.OnUsage(c.usage())
	}
}

func (c *conversation) now() time.Time {
	if c.opts.Now != nil {
		return c.opts.Now()
	}
	return time.Now()
}

func (c *conversation) activity() {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.current != nil && !c.current.done && c.opts.Watch != nil {
		c.opts.Watch.Output()
	}
}

func (c *conversation) notification(method string, params map[string]any) {
	c.mu.Lock()
	defer c.mu.Unlock()
	switch method {
	case "thread/tokenUsage/updated":
		if !c.sameThread(params) {
			return
		}
		if report := codexoutput.ThreadTotals(params["tokenUsage"]); report != nil {
			folded := codexoutput.FoldTokenTotals(c.counted, *report)
			c.counted = &folded
			c.reportUsage()
		}
		return
	case "account/rateLimits/updated":
		c.rateLimits = codexoutput.MergeRateLimits(c.rateLimits, params["rateLimits"], c.now().UnixMilli())
		return
	}
	turn := c.current
	if turn == nil || turn.done || !c.sameThread(params) {
		return
	}
	turnID, ok := params["turnId"].(string)
	if !ok {
		turnID, ok = field(params, "turn", "id").(string)
	}
	if !ok || c.finished[turnID] {
		return
	}
	if turn.started && turnID != turn.id {
		return
	}
	switch method {
	case "turn/started":
		turn.id, turn.started = turnID, true
	case "item/completed":
		item, _ := params["item"].(map[string]any)
		text, isText := item["text"].(string)
		if item["type"] != "agentMessage" || !isText {
			return
		}
		turn.messages[turnID] = append(turn.messages[turnID], message{text: text, final: item["phase"] == "final_answer"})
	case "turn/completed":
		turn.id, turn.started = turnID, true
		turn.status = field(params, "turn", "status")
		turn.items = field(params, "turn", "items")
		turn.done = true
		if c.unwatch != nil {
			c.unwatch()
		}
		c.wake()
	}
}

// request answers a server request. Nothing is ever approved or answered for the agent: the turn that asked
// ends without it.
func (c *conversation) request(method string, params map[string]any) reply {
	refuse := func(result any) reply {
		c.mu.Lock()
		if c.current != nil && !c.current.done && c.sameThread(params) {
			c.current.inputRequested = true
			c.wake()
		}
		c.mu.Unlock()
		return reply{result: result}
	}
	switch method {
	case "item/tool/call":
		return reply{result: map[string]any{
			"success":      false,
			"contentItems": []any{map[string]any{"type": "inputText", "text": unsupportedTool}},
		}}
	case "item/commandExecution/requestApproval", "item/fileChange/requestApproval":
		return refuse(map[string]any{"decision": "cancel"})
	case "item/permissions/requestApproval":
		return refuse(map[string]any{"permissions": map[string]any{}, "scope": "turn"})
	case "execCommandApproval", "applyPatchApproval":
		return refuse(map[string]any{"decision": "abort"})
	case "item/tool/requestUserInput":
		return refuse(map[string]any{"answers": map[string]any{}})
	case "mcpServer/elicitation/request":
		return refuse(map[string]any{"action": "cancel"})
	}
	return unsupportedMethod
}

// until waits until the condition holds, the session ended, a stall was ordered or the context ended.
func (c *conversation) until(ctx context.Context, condition func() bool) {
	for {
		c.mu.Lock()
		met := condition() || c.ended() || c.stalled || ctx.Err() != nil
		c.mu.Unlock()
		if met {
			return
		}
		select {
		case <-c.wakeUp:
		case <-ctx.Done():
		}
	}
}

// answer is the turn's final answer: its last final message, else its last message, else the text of the
// last agent message the completed turn listed.
func answer(turn *turnState) string {
	messages := turn.messages[turn.id]
	for i := len(messages) - 1; i >= 0; i-- {
		if messages[i].final {
			return messages[i].text
		}
	}
	if len(messages) > 0 {
		return messages[len(messages)-1].text
	}
	items, _ := turn.items.([]any)
	for i := len(items) - 1; i >= 0; i-- {
		if field(items[i], "type") == "agentMessage" {
			text, _ := field(items[i], "text").(string)
			return text
		}
	}
	return ""
}

// open starts the session and observes its end: once it ended, the connection closes and the loop wakes.
func (c *conversation) open(ctx context.Context) (Session, error) {
	session, err := c.opts.Open(ctx, c.conn.receive)
	if err != nil {
		return nil, fmt.Errorf("start the app-server: %w", err)
	}
	c.conn.attach(session)
	go func() {
		result := session.Wait()
		c.mu.Lock()
		c.exit = &result
		c.mu.Unlock()
		c.conn.close()
		c.wake()
		close(c.exited)
	}()
	return session, nil
}

// shutdown ends the server after the session: input closed first, then the process group if it does not
// exit. A paused tree is stopped at once.
func (c *conversation) shutdown(session Session, paused bool) {
	c.mu.Lock()
	ended := c.ended()
	c.mu.Unlock()
	if !ended {
		if paused {
			session.Stop()
		} else {
			session.End()
			timer := time.NewTimer(gracefulExit)
			select {
			case <-c.exited:
			case <-timer.C:
			}
			timer.Stop()
			c.mu.Lock()
			ended = c.ended()
			c.mu.Unlock()
			if !ended {
				session.Stop()
			}
		}
	}
	<-c.exited
}

func newConversation(opts Options) *conversation {
	c := &conversation{
		opts:     opts,
		conn:     newConnection(opts.ReadTimeout),
		finished: map[string]bool{},
		wakeUp:   make(chan struct{}, 1),
		exited:   make(chan struct{}),
	}
	c.conn.onActivity = c.activity
	c.conn.onNotification = c.notification
	c.conn.onRequest = c.request
	return c
}

// Converse runs one thread of the app-server: the prompt first, then the input AfterTurn returns, until it
// ends the session, the turn limit, the deadline, a stall, a refused input request, the end of the server
// or the end of the context. The server is always stopped before Converse returns, and Terminated says
// whether that was confirmed. An error from the session's requests or from AfterTurn is returned only once
// the session is confirmed gone; otherwise the unconfirmed conversation is returned without it, as the
// unconfirmed end decides the outcome. A session that cannot be started returns the opener's error.
func Converse(ctx context.Context, opts Options) (Conversation, error) {
	c := newConversation(opts)
	startup := func() time.Duration {
		return max(time.Millisecond, min(max(opts.ReadTimeout, StartupTimeout), time.Until(opts.Deadline)))
	}
	session, err := c.open(ctx)
	if err != nil {
		return Conversation{}, err
	}
	var (
		text              string
		timedOut          bool
		finishedOnPurpose bool
		paused            bool
		reviewed          bool
	)
	failure := func() error {
		initialized, err := c.conn.request("initialize", initializeParams(), startup())
		if err != nil {
			return err
		}
		if !isObject(initialized) {
			return toolUnavailable()
		}
		c.conn.notify("initialized")
		started, err := c.conn.request("thread/start", threadStart, startup())
		if err != nil {
			return err
		}
		thread, ok := field(started, "thread", "id").(string)
		if !ok {
			return toolUnavailable()
		}
		c.mu.Lock()
		c.threadID, c.threadStarted = thread, true
		c.mu.Unlock()
		input := opts.Prompt
		for number := 1; ; number++ {
			c.mu.Lock()
			ended := c.ended()
			c.mu.Unlock()
			if ctx.Err() != nil || ended {
				return nil
			}
			if !time.Now().Before(opts.Deadline) {
				timedOut = true
				return nil
			}
			turn := &turnState{messages: map[string][]message{}}
			c.mu.Lock()
			c.turns = number
			c.reportUsage()
			c.current = turn
			c.mu.Unlock()
			if opts.Watch != nil {
				unwatch := opts.Watch.Begin(func(time.Duration) {
					c.mu.Lock()
					defer c.mu.Unlock()
					if turn.done {
						return
					}
					c.stalled = true
					c.wake()
				})
				c.mu.Lock()
				c.unwatch = unwatch
				c.mu.Unlock()
			}
			result, err := c.conn.requestDefault("turn/start", turnStartParams{
				ThreadID:     thread,
				Input:        []textInput{{Type: "text", Text: input, TextElements: []any{}}},
				OutputSchema: opts.OutputSchema,
			})
			if err != nil {
				return err
			}
			startedID, ok := field(result, "turn", "id").(string)
			if !ok {
				return toolUnavailable()
			}
			c.mu.Lock()
			if !turn.started {
				turn.id, turn.started = startedID, true
			}
			c.mu.Unlock()
			c.until(ctx, func() bool { return turn.done || turn.inputRequested })
			c.mu.Lock()
			unwatch := c.unwatch
			c.mu.Unlock()
			if unwatch != nil {
				unwatch()
			}
			c.mu.Lock()
			// A turn that completed is not stalled, even when a stall order came in the same instant.
			if turn.done {
				c.stalled = false
			}
			done, asked, turnID := turn.done, turn.inputRequested, turn.id
			c.mu.Unlock()
			if asked {
				if !done {
					_, _ = c.conn.requestDefault("turn/interrupt", turnInterruptParams{ThreadID: thread, TurnID: turnID})
				}
				c.mu.Lock()
				c.inputRequested = true
				c.mu.Unlock()
				finishedOnPurpose = true
				return nil
			}
			if !done {
				return nil
			}
			c.mu.Lock()
			c.finished[turnID] = true
			completed := turn.status == "completed"
			if completed {
				text = answer(turn)
			}
			c.mu.Unlock()
			if !completed {
				return nil
			}
			last := number >= opts.MaxTurns
			pid := session.Pid()
			// Pausing is not cancelled with the context: a tree half stopped must not be left behind.
			paused = pid == 0 || process.PauseTree(context.WithoutCancel(ctx), pid, 0)
			finishedOnPurpose = true
			// Checks never run beside a session that could not be stopped; the caller checks after it ends.
			if !paused {
				return nil
			}
			reviewed = true
			next, more, err := opts.AfterTurn(ctx, Turn{Number: number, Text: text, Last: last})
			if err != nil {
				return err
			}
			if !more || last {
				return nil
			}
			reviewed = false
			finishedOnPurpose = false
			if pid != 0 {
				process.ResumeTree(pid)
			}
			paused = false
			input = next
		}
	}()
	c.mu.Lock()
	unwatch := c.unwatch
	c.mu.Unlock()
	if unwatch != nil {
		unwatch()
	}
	c.shutdown(session, paused)

	c.mu.Lock()
	defer c.mu.Unlock()
	ending := *c.exit
	conversation := Conversation{
		Result: process.Result{
			Terminated: ending.Terminated,
			Aborted:    ending.Aborted || (!finishedOnPurpose && ctx.Err() != nil),
			TimedOut:   ending.TimedOut || timedOut,
			Overflow:   ending.Overflow || c.conn.overflowed(),
			Stalled:    c.stalled,
		},
		Text:           text,
		Usage:          c.usage(),
		RateLimits:     c.rateLimits,
		Turns:          c.turns,
		InputRequested: c.inputRequested,
		Reviewed:       reviewed,
	}
	// Only a session this client ended on purpose counts as a completed invocation.
	switch {
	case finishedOnPurpose && !c.stalled:
		conversation.Code = intPointer(0)
	case ending.Code != nil && *ending.Code == 0:
		conversation.Code = intPointer(1)
	default:
		conversation.Code = ending.Code
	}
	if !conversation.Terminated || failure == nil {
		return conversation, nil
	}
	return Conversation{}, failure
}

func intPointer(value int) *int { return &value }

// Probe is the readiness proof of the app-server path.
type Probe struct {
	process.Result
	// Ready means the server initialized and started a thread.
	Ready bool
	// Step is the handshake step that failed; empty once the server is ready.
	Step contract.ProbeFailureStage
}

// ProbeAppServer proves the app-server path in the given session: it initializes and starts an ephemeral
// thread, which needs no model or network, and then ends the server. Each request waits at most timeout.
// Ready is false on any protocol failure; a session that cannot be started returns the opener's error.
func ProbeAppServer(ctx context.Context, open Opener, timeout time.Duration) (Probe, error) {
	c := newConversation(Options{Open: open, ReadTimeout: timeout})
	// The probe answers no notification and refuses every server request.
	c.conn.onActivity = func() {}
	c.conn.onNotification = func(string, map[string]any) {}
	c.conn.onRequest = func(string, map[string]any) reply { return unsupportedMethod }
	session, err := c.open(ctx)
	if err != nil {
		return Probe{}, err
	}
	ready := false
	step := contract.AppServerInitialize
	func() {
		initialized, err := c.conn.requestDefault("initialize", initializeParams())
		if err != nil {
			return
		}
		c.conn.notify("initialized")
		step = contract.AppServerThread
		started, err := c.conn.requestDefault("thread/start", threadStart)
		if err != nil {
			return
		}
		_, thread := field(started, "thread", "id").(string)
		ready = isObject(initialized) && thread
		if ready {
			step = ""
		}
	}()
	c.shutdown(session, false)
	c.mu.Lock()
	defer c.mu.Unlock()
	return Probe{Result: *c.exit, Ready: ready, Step: step}, nil
}
