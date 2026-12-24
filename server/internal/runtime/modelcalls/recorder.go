package modelcalls

import (
	"math"
	"strings"
	"sync"
	"time"

	"github.com/haandol/milo/server/internal/jsjson"
)

const completed = "response.completed"

var terminal = map[string]bool{completed: true, "response.incomplete": true, "response.failed": true}

// Recorder records the model calls of one round as the trusted gateway forwards them, as metadata only. A
// request that begins with the conversation of the latest recorded call (its request, then its response)
// records only the messages after it, and Earlier names that call; the conversation is known by its messages'
// fingerprints, never by their content. Each side of a call, the messages it added and its response, keeps at
// most CallMessagesMax messages, the latest, and counts the others as Dropped. A round of more than CallsMax
// calls, more than an output holds, reports none. A Recorder is safe for concurrent use.
type Recorder struct {
	now func() int64

	mu         sync.Mutex
	recorded   []Call
	overflowed bool
	// conversation is the fingerprints of the latest recorded call's request messages then its response.
	conversation *conversation
	// inputTokens and outputTokens are what every call reported, kept even once the calls overflow.
	inputTokens, outputTokens int64
}

type conversation struct {
	call     int
	messages []string
}

// NewRecorder returns a recorder whose calls are timed by now, in milliseconds since the Unix epoch; nil
// means the system clock.
func NewRecorder(now func() int64) *Recorder {
	if now == nil {
		now = func() int64 { return time.Now().UnixMilli() }
	}
	return &Recorder{now: now}
}

// Capture is one call's response as it streams through the gateway; it never changes what the caller
// receives. A Capture is safe for concurrent use.
type Capture struct {
	recorder  *Recorder
	model     string
	startedAt int64

	mu      sync.Mutex
	stream  bool
	ended   bool
	broken  bool
	request []string
	input   []Message
	earlier *Earlier
	dropped int
	decoder utf8Decoder
	buffer  string
	// response is the provider's response once read; responded is false while there is none.
	response  any
	responded bool
	status    string
}

// Begin starts recording the call whose request body, the JSON the gateway forwards, is body. A request that
// cannot be read is recorded without its messages.
func (r *Recorder) Begin(body []byte) *Capture {
	c := &Capture{recorder: r, startedAt: r.now()}
	request, err := parseJSON(jsjson.DecodeUTF8(body))
	if err != nil {
		request = &object{values: map[string]any{}}
	}
	model, present := get(request, "model")
	c.model = prefix(toString(model, present), 200)
	all := messages(property(request, "input"))
	c.request = fingerprints(all)
	r.mu.Lock()
	previous := r.conversation
	r.mu.Unlock()
	// The messages the request repeats from the latest call's conversation are that call's, not this one's.
	shared := 0
	if previous != nil {
		for shared < len(c.request) && shared < len(previous.messages) && c.request[shared] == previous.messages[shared] {
			shared++
		}
		if shared > 0 {
			c.earlier = &Earlier{Call: int64(previous.call), Messages: int64(shared)}
		}
	}
	added := metadata(all[shared:])
	c.input = latest(added)
	c.dropped = len(added) - len(c.input)
	return c
}

// Streaming sets whether the response is an event stream; it is known once the provider answered.
func (c *Capture) Streaming(value bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.stream = value
}

// Chunk reads the next bytes of the response.
func (c *Capture) Chunk(data []byte) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.broken || c.ended {
		return
	}
	c.buffer += c.decoder.write(data)
	if !c.stream {
		return
	}
	c.buffer = normalizeLineEnds(c.buffer)
	for {
		end := strings.Index(c.buffer, "\n\n")
		if end < 0 {
			return
		}
		block := c.buffer[:end]
		c.buffer = c.buffer[end+2:]
		if !c.event(block) {
			c.broken = true
			return
		}
	}
}

// normalizeLineEnds turns every line end into a line feed, except a final carriage return whose line feed
// may not have arrived yet.
func normalizeLineEnds(s string) string {
	if !strings.Contains(s, "\r") {
		return s
	}
	var b strings.Builder
	b.Grow(len(s))
	for i := 0; i < len(s); i++ {
		if s[i] != '\r' {
			b.WriteByte(s[i])
			continue
		}
		switch {
		case i+1 < len(s) && s[i+1] == '\n':
			b.WriteByte('\n')
			i++
		case i+1 == len(s):
			b.WriteByte('\r')
		default:
			b.WriteByte('\n')
		}
	}
	return b.String()
}

// event reads one server-sent event; a terminal response event carries the response. It reports false when
// the event cannot be read, which breaks the capture.
func (c *Capture) event(block string) bool {
	var name string
	var data []string
	for _, line := range strings.Split(block, "\n") {
		switch {
		case strings.HasPrefix(line, "event:"):
			name = strings.TrimFunc(line[6:], jsjson.IsSpace)
		case strings.HasPrefix(line, "data: "):
			data = append(data, line[6:])
		case strings.HasPrefix(line, "data:"):
			data = append(data, line[5:])
		}
	}
	payload := strings.Join(data, "\n")
	if (name != "" && !terminal[name]) || payload == "" || payload == "[DONE]" {
		return true
	}
	if name == "" && !strings.Contains(payload, `"response.`) {
		return true
	}
	parsed, err := parseJSON(payload)
	if err != nil || parsed == nil {
		return false
	}
	kind, _ := property(parsed, "type").(string)
	if response := property(parsed, "response"); terminal[kind] && truthy(response) {
		c.response, c.responded, c.status = response, true, kind
	}
	return true
}

// End records the call; ok is false when the provider refused the call or the stream broke. Only the first
// end counts.
func (c *Capture) End(ok bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.ended {
		return
	}
	c.ended = true
	if !c.stream && !c.broken {
		c.response, c.responded = nil, false
		if parsed, err := parseJSON(c.buffer + c.decoder.end()); err == nil && parsed != nil {
			c.response, c.responded = parsed, true
			if status, present := get(parsed, "status"); !present || status == "completed" {
				c.status = completed
			} else {
				c.status = ""
			}
		}
	}
	c.buffer = ""
	var usage, output any
	if c.responded {
		usage = property(c.response, "usage")
		output = property(c.response, "output")
	}
	read := messages(output)
	answered := metadata(read)
	// Like the messages a request added, a response keeps its latest ones: its last tool calls and answer.
	kept := latest(answered)
	dropped := c.dropped + len(answered) - len(kept)
	r := c.recorder
	call := Call{
		Model:        c.model,
		StartedAt:    c.startedAt,
		DurationMS:   min(runtimeMaxActiveMS, max(0, r.now()-c.startedAt)),
		InputTokens:  count(property(usage, "input_tokens")),
		OutputTokens: count(property(usage, "output_tokens")),
		Input:        c.input,
		Output:       kept,
		Failed:       !ok || c.status != completed,
		Earlier:      c.earlier,
		Dropped:      int64(dropped),
	}
	if call.Input == nil {
		call.Input = []Message{}
	}
	if call.Output == nil {
		call.Output = []Message{}
	}
	r.add(call, append(c.request, fingerprints(read)...))
	c.request = nil
}

func (r *Recorder) add(call Call, conversationMessages []string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if call.InputTokens != nil {
		r.inputTokens += *call.InputTokens
	}
	if call.OutputTokens != nil {
		r.outputTokens += *call.OutputTokens
	}
	if r.overflowed || len(r.recorded) >= CallsMax {
		r.overflowed = true
		r.recorded = nil
		r.conversation = nil
		return
	}
	r.recorded = append(r.recorded, call)
	// The next request that continues this conversation repeats these messages first.
	r.conversation = &conversation{call: len(r.recorded) - 1, messages: conversationMessages}
}

// Tokens are the input and output tokens every ended call reported, however many calls there were.
func (r *Recorder) Tokens() (input, output int64) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.inputTokens, r.outputTokens
}

// Calls is every recorded call, oldest first.
func (r *Recorder) Calls() []Call {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.overflowed {
		return []Call{}
	}
	result := make([]Call, len(r.recorded))
	for index, call := range r.recorded {
		if call.Earlier != nil {
			earlier := *call.Earlier
			call.Earlier = &earlier
		}
		result[index] = call
	}
	return result
}

// latest keeps the last CallMessagesMax messages of a side.
func latest(side []Message) []Message {
	if len(side) > CallMessagesMax {
		return side[len(side)-CallMessagesMax:]
	}
	return side
}

// count is a token count the provider reported: a non-negative safe integer, or nil.
func count(value any) *int64 {
	f, ok := value.(float64)
	if !ok || f < 0 || f != math.Trunc(f) || f > 1<<53-1 {
		return nil
	}
	n := int64(f)
	return &n
}
