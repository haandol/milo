package task

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"net"
	"os"
	"slices"
	"strings"
	"sync"
	"sync/atomic"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/watch"
)

// The worker's channel is a Unix stream socket the worker inherits as descriptor ChannelFD, carrying one JSON
// document per line in each direction: Node's IPC channel with JSON serialization, so a Node worker and a Go
// worker speak it alike. Closing it is a disconnect.
const (
	// ChannelFD is the worker's descriptor for the channel.
	ChannelFD = 3
	// ChannelVariable names the channel's descriptor in the worker's environment, as Node reads it.
	ChannelVariable = "NODE_CHANNEL_FD"
	// SerializationVariable names the channel's serialization in the worker's environment, as Node reads it.
	SerializationVariable = "NODE_CHANNEL_SERIALIZATION_MODE"
)

// The messages the task sends the worker.
const (
	// MessageLaunch starts the worker's operation, once it booted.
	MessageLaunch = "launch"
	// MessageRun hands a ready worker the loopback model gateway, which starts the work.
	MessageRun = "run"
	// MessageCancel asks the worker to stop its work and report what it has.
	MessageCancel = "cancel"
	// MessageStall orders the worker's waiting model process stopped as stalled if it stayed that quiet.
	MessageStall = "stall"
)

// The messages the worker sends the task.
const (
	// MessageBoot says the worker listens for its launch.
	MessageBoot = "boot"
	// MessageReady carries the worker's readiness once its native probe passed; the work waits for its run.
	MessageReady = "ready"
	// MessageStarted says the work actually started, at a Unix time in milliseconds.
	MessageStarted = "started"
	// MessagePhase reports the step the running work reached.
	MessagePhase = "phase"
	// MessageModel reports what the work's model process did: a watch event.
	MessageModel = "model"
	// MessageCompleted carries the round's outcome; it proves nothing until the worker ended normally.
	MessageCompleted = "completed"
	// MessageProbed answers a probe's readiness.
	MessageProbed = "probed"
	// MessageDiscarded answers a cached workspace's removal.
	MessageDiscarded = "discarded"
)

// Launch is the operation the worker performs: a round of Input, a probe when Input is nil and Discard is
// absent, or a cached workspace's removal when Discard is present (null for a removal without a hook). It
// carries only operation data and image tool paths; keys and signed object grants never enter it.
type Launch struct {
	Type           string                                  `json:"type"`
	Input          *contract.RuntimeInput                  `json:"input"`
	Model          string                                  `json:"model"`
	Sandbox        LaunchSandbox                           `json:"sandbox"`
	WorkspaceCache string                                  `json:"workspaceCache,omitempty"`
	Discard        contract.Nullable[contract.DiscardHook] `json:"discard,omitzero"`
}

// LaunchSandbox is the isolation the worker builds, as the channel carries it; empty fields are its defaults.
type LaunchSandbox struct {
	CodexExecutable    string   `json:"codexExecutable"`
	NodeExecutable     string   `json:"nodeExecutable,omitempty"`
	ADRWriterPath      string   `json:"adrWriterPath"`
	OntologyWriterPath string   `json:"ontologyWriterPath"`
	WorkRoot           string   `json:"workRoot,omitempty"`
	RuntimeReadRoots   []string `json:"runtimeReadRoots,omitempty"`
	BwrapExecutable    string   `json:"bwrapExecutable,omitempty"`
	UnshareExecutable  string   `json:"unshareExecutable,omitempty"`
	MiseExecutable     string   `json:"miseExecutable,omitempty"`
	ToolsRoot          string   `json:"toolsRoot,omitempty"`
	ModelCatalog       string   `json:"modelCatalog,omitempty"`
}

// NewLaunchSandbox is opts as the channel carries them.
func NewLaunchSandbox(opts sandbox.Options) LaunchSandbox {
	return LaunchSandbox{
		CodexExecutable:    opts.CodexExecutable,
		NodeExecutable:     opts.NodeExecutable,
		ADRWriterPath:      opts.ADRWriterPath,
		OntologyWriterPath: opts.OntologyWriterPath,
		WorkRoot:           opts.WorkRoot,
		RuntimeReadRoots:   opts.RuntimeReadRoots,
		BwrapExecutable:    opts.BwrapExecutable,
		UnshareExecutable:  opts.UnshareExecutable,
		MiseExecutable:     opts.MiseExecutable,
		ToolsRoot:          opts.ToolsRoot,
		ModelCatalog:       opts.ModelCatalog,
	}
}

// Options are the sandbox options the launch carries.
func (s LaunchSandbox) Options() sandbox.Options {
	return sandbox.Options{
		CodexExecutable:    s.CodexExecutable,
		NodeExecutable:     s.NodeExecutable,
		ADRWriterPath:      s.ADRWriterPath,
		OntologyWriterPath: s.OntologyWriterPath,
		WorkRoot:           s.WorkRoot,
		RuntimeReadRoots:   s.RuntimeReadRoots,
		BwrapExecutable:    s.BwrapExecutable,
		UnshareExecutable:  s.UnshareExecutable,
		MiseExecutable:     s.MiseExecutable,
		ToolsRoot:          s.ToolsRoot,
		ModelCatalog:       s.ModelCatalog,
	}
}

type runOrder struct {
	Type    string `json:"type"`
	BaseURL string `json:"baseUrl"`
}

type cancelOrder struct {
	Type string `json:"type"`
}

type stallOrder struct {
	Type    string `json:"type"`
	QuietMS int64  `json:"quietMs"`
}

// message is one worker message the task accepted; only the fields of its type are set.
type message struct {
	kind      string
	readiness contract.RuntimeProbeReadiness
	at        int64
	phase     contract.RuntimeObservationPhase
	event     watch.Event
	outcome   Outcome
	discarded DiscardResult
}

var errMessage = errors.New("invalid worker message")

// The keys each worker message has, all required and no other.
var messageKeys = map[string][]string{
	MessageBoot:      {"type"},
	MessageReady:     {"type", "readiness"},
	MessageStarted:   {"type", "at"},
	MessagePhase:     {"type", "phase"},
	MessageModel:     {"type", "event"},
	MessageCompleted: {"type", "outcome"},
	MessageProbed:    {"type", "readiness"},
	MessageDiscarded: {"type", "discarded", "hook"},
}

// parseMessage accepts one line of the channel as a worker message, strictly; internal reports a message of
// Node's own channel, which never reaches the task.
func parseMessage(line []byte) (parsed message, internal bool, err error) {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(line, &fields); err != nil || fields == nil {
		return message{}, false, errMessage
	}
	if command, ok := stringValue(fields["cmd"]); ok && len(command) > len("NODE_") && strings.HasPrefix(command, "NODE_") {
		return message{}, true, nil
	}
	kind, ok := stringValue(fields["type"])
	if !ok || !exactKeys(fields, messageKeys[kind]) {
		return message{}, false, errMessage
	}
	parsed.kind = kind
	switch kind {
	case MessageReady, MessageProbed:
		parsed.readiness, ok = readinessValue(fields["readiness"])
	case MessageStarted:
		var at float64
		at, ok = integerValue(fields["at"])
		// A time past int64 cannot be one the worker read from its clock.
		ok = ok && at < math.MaxInt64
		parsed.at = int64(at)
	case MessagePhase:
		phase, _ := stringValue(fields["phase"])
		parsed.phase = contract.RuntimeObservationPhase(phase)
		ok = slices.Contains(domain.RuntimePhases[:], parsed.phase)
	case MessageModel:
		event, _ := stringValue(fields["event"])
		parsed.event = watch.Event(event)
		ok = parsed.event == watch.Waiting || parsed.event == watch.Output || parsed.event == watch.Idle
	case MessageCompleted:
		parsed.outcome, ok = outcomeValue(fields["outcome"])
	case MessageDiscarded:
		parsed.discarded.Discarded, ok = boolValue(fields["discarded"])
		if ok {
			parsed.discarded.Hook, ok = nullableDocument[contract.HookResult]("hookResult", fields["hook"])
		}
	}
	if !ok {
		return message{}, false, errMessage
	}
	return parsed, false, nil
}

func exactKeys(fields map[string]json.RawMessage, keys []string) bool {
	if keys == nil || len(fields) != len(keys) {
		return false
	}
	for _, key := range keys {
		if _, present := fields[key]; !present {
			return false
		}
	}
	return true
}

func isNull(raw json.RawMessage) bool { return bytes.Equal(raw, []byte("null")) }

func stringValue(raw json.RawMessage) (string, bool) {
	var value string
	if len(raw) == 0 || raw[0] != '"' || json.Unmarshal(raw, &value) != nil {
		return "", false
	}
	return value, true
}

func nullableString(raw json.RawMessage) (*string, bool) {
	if isNull(raw) {
		return nil, true
	}
	value, ok := stringValue(raw)
	return &value, ok
}

func boolValue(raw json.RawMessage) (bool, bool) {
	switch string(raw) {
	case "true":
		return true, true
	case "false":
		return false, true
	}
	return false, false
}

// integerValue accepts a non-negative integral JSON number.
func integerValue(raw json.RawMessage) (float64, bool) {
	var value float64
	if len(raw) == 0 || (raw[0] != '-' && (raw[0] < '0' || raw[0] > '9')) || json.Unmarshal(raw, &value) != nil {
		return 0, false
	}
	return value, value >= 0 && value == math.Trunc(value)
}

func readinessValue(raw json.RawMessage) (contract.RuntimeProbeReadiness, bool) {
	var fields map[string]json.RawMessage
	var readiness contract.RuntimeProbeReadiness
	if json.Unmarshal(raw, &fields) != nil ||
		!exactKeys(fields, []string{"runtime", "codex", "adrWriter", "ontologyWriter", "modelConfigured"}) {
		return readiness, false
	}
	var ok [5]bool
	readiness.Runtime, ok[0] = boolValue(fields["runtime"])
	readiness.Codex, ok[1] = nullableString(fields["codex"])
	readiness.AdrWriter, ok[2] = nullableString(fields["adrWriter"])
	readiness.OntologyWriter, ok[3] = nullableString(fields["ontologyWriter"])
	readiness.ModelConfigured, ok[4] = boolValue(fields["modelConfigured"])
	return readiness, !slices.Contains(ok[:], false)
}

// nullableDocument accepts null or a valid instance of the named contract document.
func nullableDocument[T any](name string, raw json.RawMessage) (*T, bool) {
	if isNull(raw) {
		return nil, true
	}
	var value T
	if contract.Decode(name, raw, &value) != nil {
		return nil, false
	}
	return &value, true
}

func outcomeValue(raw json.RawMessage) (Outcome, bool) {
	var fields map[string]json.RawMessage
	var outcome Outcome
	if json.Unmarshal(raw, &fields) != nil || !exactKeys(fields, []string{"result", "error", "terminated", "activeMs"}) {
		return outcome, false
	}
	var ok [4]bool
	outcome.Result, ok[0] = nullableDocument[contract.RuntimeResult]("runtimeResult", fields["result"])
	outcome.Error, ok[1] = nullableDocument[contract.RuntimeError]("runtimeError", fields["error"])
	outcome.Terminated, ok[2] = boolValue(fields["terminated"])
	var activeMS float64
	activeMS, ok[3] = integerValue(fields["activeMs"])
	ok[3] = ok[3] && activeMS <= maxSafeInteger
	outcome.ActiveMS = int64(activeMS)
	return outcome, !slices.Contains(ok[:], false)
}

// maxSafeInteger is the largest integer a JSON number carries exactly.
const maxSafeInteger = 1<<53 - 1

// maxLineBytes bounds one message: a round's result is at most the output document's size, with room for its
// envelope.
const maxLineBytes = contract.OutputMaxBytes + 1<<20

// inbound is one line the worker sent, or the channel's end.
type inbound struct {
	line []byte
	end  bool
}

// channel is the task's end of the worker's channel. Sends are queued and written in order without waiting
// for the worker to read them; it is safe for concurrent use.
type channel struct {
	conn      *net.UnixConn
	connected atomic.Bool

	mu      sync.Mutex
	queue   []outgoing
	wake    chan struct{}
	failed  chan contract.RuntimeError
	stopped chan struct{}
	once    sync.Once
}

// outgoing is a queued message and the failure code its loss reports, if any.
type outgoing struct {
	data    []byte
	failure contract.RuntimeError
}

func newChannel(file *os.File) (*channel, error) {
	conn, err := net.FileConn(file)
	file.Close()
	if err != nil {
		return nil, fmt.Errorf("worker channel: %w", err)
	}
	unix, ok := conn.(*net.UnixConn)
	if !ok {
		conn.Close()
		return nil, errors.New("worker channel: not a Unix socket")
	}
	c := &channel{conn: unix, wake: make(chan struct{}, 1), failed: make(chan contract.RuntimeError, 16), stopped: make(chan struct{})}
	c.connected.Store(true)
	go c.write()
	return c, nil
}

// read delivers each line the worker sends, then the channel's end, until stopped closes.
func (c *channel) read(lines chan<- inbound) {
	reader := bufio.NewReaderSize(c.conn, 64*1024)
	deliver := func(item inbound) bool {
		select {
		case lines <- item:
			return true
		case <-c.stopped:
			return false
		}
	}
	for {
		line, err := readLine(reader)
		if err != nil {
			c.connected.Store(false)
			deliver(inbound{end: true})
			return
		}
		if !deliver(inbound{line: line}) {
			return
		}
	}
}

// readLine reads one line without its newline. A line past maxLineBytes is skipped and answered as an empty
// line, which is no valid message; a partial line at the channel's end is no message at all.
func readLine(reader *bufio.Reader) ([]byte, error) {
	var line []byte
	overflow := false
	for {
		chunk, err := reader.ReadSlice('\n')
		if !overflow {
			if len(line)+len(chunk) > maxLineBytes+1 {
				overflow, line = true, nil
			} else {
				line = append(line, chunk...)
			}
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if overflow {
			return []byte{}, nil
		}
		return line[:len(line)-1], nil
	}
}

// send queues message; a message that cannot reach the worker reports failure on failed, unless failure is
// empty.
func (c *channel) send(message any, failure contract.RuntimeError) {
	data, err := json.Marshal(message)
	if err != nil || !c.connected.Load() {
		c.fail(failure)
		return
	}
	c.mu.Lock()
	c.queue = append(c.queue, outgoing{data: append(data, '\n'), failure: failure})
	c.mu.Unlock()
	select {
	case c.wake <- struct{}{}:
	default:
	}
}

func (c *channel) fail(failure contract.RuntimeError) {
	if failure == "" {
		return
	}
	select {
	case c.failed <- failure:
	default:
	}
}

func (c *channel) write() {
	for {
		select {
		case <-c.wake:
		case <-c.stopped:
			return
		}
		for {
			c.mu.Lock()
			if len(c.queue) == 0 {
				c.mu.Unlock()
				break
			}
			next := c.queue[0]
			c.queue = c.queue[1:]
			c.mu.Unlock()
			if _, err := c.conn.Write(next.data); err != nil {
				c.fail(next.failure)
			}
		}
	}
}

// disconnect closes the channel; nothing queued is sent after it.
func (c *channel) disconnect() {
	c.once.Do(func() {
		c.connected.Store(false)
		close(c.stopped)
		c.conn.Close()
	})
}
