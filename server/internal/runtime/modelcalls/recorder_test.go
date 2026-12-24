package modelcalls

import (
	"encoding/json"
	"fmt"
	"reflect"
	"strings"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// request is a Codex request: the conversation so far, with an earlier round's reasoning item sent back.
const request = `{"model":"fixture-model","instructions":"You are Codex.","input":[` +
	`{"type":"message","role":"developer","content":[{"type":"input_text","text":"Follow AGENTS.md."}]},` +
	`{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]},` +
	`{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"encrypted_content":"opaque-reasoning"},` +
	`{"type":"function_call","call_id":"call-1","name":"shell","arguments":"{\"command\":[\"cat\",\"guide.md\"]}"},` +
	`{"type":"function_call_output","call_id":"call-1","output":"Teh guide"}],` +
	`"tools":[{"type":"function","name":"shell"}],"stream":true}`

const completedResponse = `{"id":"resp-1","model":"fixture-model","status":"completed","output":[` +
	`{"type":"reasoning","summary":[{"type":"summary_text","text":"hidden plan"}],"content":[]},` +
	`{"type":"message","role":"assistant","content":[{"type":"output_text","text":"<think>more hidden plan</think>I will fix the typo."}]},` +
	`{"type":"function_call","call_id":"call-2","name":"apply_patch","arguments":"{\"patch\":\"...\"}"}],` +
	`"usage":{"input_tokens":120,"output_tokens":30,"total_tokens":150}}`

var events = "event: response.created\r\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\"}}\r\n\r\n" +
	"event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"I will\"}\r\n\r\n" +
	"event: response.completed\r\ndata: {\"type\":\"response.completed\",\"response\":" + completedResponse + "}\r\n\r\n"

func pieces(text string, size int) [][]byte {
	data := []byte(text)
	var result [][]byte
	for index := 0; index < len(data); index += size {
		result = append(result, data[index:min(index+size, len(data))])
	}
	return result
}

// clock answers the given times in turn, then zero.
func clock(values ...int64) func() int64 {
	return func() int64 {
		if len(values) == 0 {
			return 0
		}
		value := values[0]
		values = values[1:]
		return value
	}
}

func encode(t *testing.T, value any) []byte {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func usage(index int) map[string]any {
	return map[string]any{"input_tokens": index + 1, "output_tokens": 1}
}

// answer records one call whose provider answered with a JSON response.
func answer(t *testing.T, recorder *Recorder, body any, response any, ok bool) {
	t.Helper()
	capture := recorder.Begin(encode(t, body))
	capture.Streaming(false)
	capture.Chunk(encode(t, response))
	capture.End(ok)
}

func expectJSON(t *testing.T, got, want any) {
	t.Helper()
	if g, w := string(encode(t, got)), string(encode(t, want)); g != w {
		t.Fatalf("got  %s\nwant %s", g, w)
	}
}

func ptr[T any](value T) *T { return &value }

func textMessage(role Role, content string) Message {
	return Message{Role: role, Parts: []Part{{Type: TextPart, Length: int64(len(content))}}}
}

// absent fails when the recorded calls carry any of the texts.
func absent(t *testing.T, calls []Call, texts ...string) {
	t.Helper()
	encoded := string(encode(t, calls))
	for _, text := range texts {
		if strings.Contains(encoded, text) {
			t.Fatalf("recorded calls contain %q: %s", text, encoded)
		}
	}
}

func valid(t *testing.T, calls []Call) {
	t.Helper()
	if err := Validate(calls); err != nil {
		t.Fatalf("recorded calls are not valid: %v", err)
	}
}

func TestKeepsTheMetadataOfRequestAndResponseMessagesWithToolCallsAndUsageButNoContentOrReasoning(t *testing.T) {
	t.Parallel()
	recorder := NewRecorder(clock(1_000, 1_750))
	capture := recorder.Begin([]byte(request))
	capture.Streaming(true)
	// Chunk edges fall inside events, line ends and multi-byte characters alike.
	for _, piece := range pieces(events, 7) {
		capture.Chunk(piece)
	}
	capture.End(true)
	calls := recorder.Calls()
	if len(calls) != 1 {
		t.Fatalf("recorded %d calls; want 1", len(calls))
	}
	expectJSON(t, calls[0], Call{
		Model:        "fixture-model",
		StartedAt:    1_000,
		DurationMS:   750,
		InputTokens:  ptr[int64](120),
		OutputTokens: ptr[int64](30),
		Input: []Message{
			textMessage(System, "Follow AGENTS.md."),
			textMessage(User, "Fix the guide."),
			{Role: Assistant, Parts: []Part{{Type: ToolCallPart, ID: ptr("call-1"), Name: "shell", Length: int64(len(`{"command":["cat","guide.md"]}`))}}},
			{Role: Tool, Parts: []Part{{Type: ToolCallResponsePart, ID: ptr("call-1"), Length: int64(len("Teh guide"))}}},
		},
		Output: []Message{
			// The length is the text's without the reasoning written inline into it.
			textMessage(Assistant, "I will fix the typo."),
			{Role: Assistant, Parts: []Part{{Type: ToolCallPart, ID: ptr("call-2"), Name: "apply_patch", Length: int64(len(`{"patch":"..."}`))}}},
		},
		Failed: false,
	})
	absent(t, recorder.Calls(), "hidden plan", "opaque-reasoning", "AGENTS.md", "Fix the guide", "guide.md", "Teh guide", "fix the typo", "...")
	valid(t, recorder.Calls())
}

func TestReadsAJSONResponseAndRecordsARefusedOrBrokenCallAsFailedWithoutItsOutput(t *testing.T) {
	t.Parallel()
	recorder := NewRecorder(clock(0, 10, 20, 25, 30, 40))
	json := recorder.Begin([]byte(strings.Replace(request, `"stream":true`, `"stream":false`, 1)))
	json.Streaming(false)
	for _, piece := range pieces(completedResponse, 5) {
		json.Chunk(piece)
	}
	json.End(true)
	refused := recorder.Begin([]byte(request))
	refused.End(false)
	refused.End(true)
	broken := recorder.Begin([]byte(request))
	broken.Streaming(true)
	broken.Chunk([]byte(events[:120]))
	broken.End(true)
	calls := recorder.Calls()
	if len(calls) != 3 {
		t.Fatalf("recorded %d calls; want 3", len(calls))
	}
	answered, rejected, cut := calls[0], calls[1], calls[2]
	if answered.Failed || *answered.InputTokens != 120 || *answered.OutputTokens != 30 || answered.DurationMS != 10 {
		t.Fatalf("answered call = %+v", answered)
	}
	if len(answered.Output) != 2 {
		t.Fatalf("answered call output has %d messages; want 2", len(answered.Output))
	}
	if !rejected.Failed || len(rejected.Output) != 0 || rejected.InputTokens != nil || rejected.OutputTokens != nil {
		t.Fatalf("refused call = %+v", rejected)
	}
	// The retried request repeats the answered call's request messages: it adds none and points to them.
	if len(rejected.Input) != 0 || !reflect.DeepEqual(rejected.Earlier, &Earlier{Call: 0, Messages: 4}) {
		t.Fatalf("refused call input = %v, earlier = %v", rejected.Input, rejected.Earlier)
	}
	if !cut.Failed || len(cut.Output) != 0 || len(cut.Input) != 0 || !reflect.DeepEqual(cut.Earlier, &Earlier{Call: 1, Messages: 4}) {
		t.Fatalf("broken call = %+v", cut)
	}
}

func TestIsBoundedInMessagesAndRecordsTheLengthOfAnyText(t *testing.T) {
	t.Parallel()
	recorder := NewRecorder(nil)
	long := strings.Repeat("s", 100_000) + "é😀"
	for index := range 3 {
		var input []any
		for item := range CallMessagesMax + 3 {
			input = append(input, map[string]any{"role": "user", "content": fmt.Sprintf("call %d message %d", index, item) + strings.Repeat("m", item)})
		}
		input = append(input, map[string]any{"type": "function_call_output", "call_id": "c", "output": long})
		recorder.Begin(encode(t, map[string]any{"model": "fixture-model", "input": input})).End(false)
	}
	calls := recorder.Calls()
	if len(calls) != 3 {
		t.Fatalf("recorded %d calls; want 3", len(calls))
	}
	// Of each call, the latest request messages are kept: its first kept message is its fifth.
	if got, want := calls[0].Input[0].Parts[0].Length, int64(len("call 0 message 4")+4); got != want {
		t.Fatalf("first call's first message has length %d; want %d", got, want)
	}
	if len(calls[0].Input) != CallMessagesMax {
		t.Fatalf("first call keeps %d messages; want %d", len(calls[0].Input), CallMessagesMax)
	}
	// A call that added more messages than one record keeps says how many of its oldest it left out.
	for index, call := range calls {
		if call.Dropped != 4 {
			t.Fatalf("call %d dropped %d; want 4", index, call.Dropped)
		}
	}
	// A text of any length is recorded by its length in UTF-16 code units, and never itself.
	if got, want := calls[0].Input[len(calls[0].Input)-1].Parts[0].Length, int64(100_000+3); got != want {
		t.Fatalf("long tool answer length = %d; want %d", got, want)
	}
	absent(t, calls, "sss", "call 0 message")
	valid(t, calls)
}

func TestRecordsOnlyTheRequestMessagesEachCallAddedAndTheEarlierCallWhoseConversationHoldsTheRest(t *testing.T) {
	t.Parallel()
	recorder := NewRecorder(clock(0, 10, 20, 30, 40, 50, 60, 70))
	call := func(input []any, output []any, ok bool) {
		answer(t, recorder, map[string]any{"model": "fixture-model", "input": input},
			map[string]any{"status": "completed", "output": output, "usage": usage(0)}, ok)
	}
	developer := map[string]any{"type": "message", "role": "developer", "content": "Follow AGENTS.md."}
	user := map[string]any{"type": "message", "role": "user", "content": "Fix the guide."}
	read := map[string]any{"type": "function_call", "call_id": "call-1", "name": "shell", "arguments": `{"command":["cat"]}`}
	toolAnswer := map[string]any{"type": "function_call_output", "call_id": "call-1", "output": "Teh guide"}
	done := map[string]any{"type": "message", "role": "assistant", "content": []any{map[string]any{"type": "output_text", "text": "Fixed."}}}
	reasoning := map[string]any{"type": "reasoning", "summary": []any{}, "encrypted_content": "opaque"}
	call([]any{developer, user}, []any{reasoning, read}, true)
	// Codex sends the conversation again with the tool's answer, and the reasoning item it was given back.
	call([]any{developer, user, reasoning, read, toolAnswer}, []any{done}, true)
	// A request that rewrote its history, as a compaction does, shares only its beginning with the last call.
	summary := map[string]any{"type": "message", "role": "user", "content": "Summary: the guide is fixed."}
	call([]any{developer, summary}, []any{}, false)
	var added, answered []any
	var contents []int64
	for index := range CallMessagesMax + 2 {
		// Each note has its own length, which tells the recorded messages apart.
		content := strings.Repeat("n", index+1)
		contents = append(contents, int64(len(content)))
		added = append(added, map[string]any{"type": "message", "role": "user", "content": content})
		answered = append(answered, map[string]any{"type": "message", "role": "assistant", "content": content})
	}
	// It also answers more messages than one record keeps: as for the messages it added, the latest of them
	// are kept: a side of more than 16 messages keeps only the latest.
	call(append([]any{developer, summary}, added...), answered, true)
	calls := recorder.Calls()
	first, second, rewritten, many := calls[0], calls[1], calls[2], calls[3]
	if roles := []Role{first.Input[0].Role, first.Input[1].Role}; len(first.Input) != 2 || !reflect.DeepEqual(roles, []Role{System, User}) {
		t.Fatalf("first call input = %+v", first.Input)
	}
	if first.Earlier != nil {
		t.Fatalf("first call names an earlier call: %+v", first.Earlier)
	}
	expectJSON(t, second.Input, []Message{{Role: Tool, Parts: []Part{{Type: ToolCallResponsePart, ID: ptr("call-1"), Length: 9}}}})
	// The first call's request and its tool call: three messages.
	if !reflect.DeepEqual(second.Earlier, &Earlier{Call: 0, Messages: 3}) {
		t.Fatalf("second call earlier = %+v", second.Earlier)
	}
	expectJSON(t, second.Output, []Message{textMessage(Assistant, "Fixed.")})
	if second.Dropped != 0 {
		t.Fatalf("second call dropped %d", second.Dropped)
	}
	expectJSON(t, rewritten.Input, []Message{textMessage(User, "Summary: the guide is fixed.")})
	if !reflect.DeepEqual(rewritten.Earlier, &Earlier{Call: 1, Messages: 1}) || !rewritten.Failed {
		t.Fatalf("rewritten call = %+v", rewritten)
	}
	if !reflect.DeepEqual(many.Earlier, &Earlier{Call: 2, Messages: 2}) || many.Dropped != 4 {
		t.Fatalf("many call earlier = %+v, dropped = %d", many.Earlier, many.Dropped)
	}
	texts := func(side []Message) []int64 {
		var result []int64
		for _, m := range side {
			result = append(result, m.Parts[0].Length)
		}
		return result
	}
	if got, want := texts(many.Output), contents[len(contents)-CallMessagesMax:]; !reflect.DeepEqual(got, want) {
		t.Fatalf("many call output = %v; want %v", got, want)
	}
	if got, want := texts(many.Input), contents[2:]; !reflect.DeepEqual(got, want) {
		t.Fatalf("many call input = %v; want %v", got, want)
	}
	absent(t, recorder.Calls(), "opaque", "nnn", "Summary")
	valid(t, recorder.Calls())
}

func TestReportsNoCallOfARoundThatMadeMoreCallsThanAnyOutputCouldHold(t *testing.T) {
	t.Parallel()
	// A record without messages, at its longest, fits its bound, so that many fill half an output at most.
	const maxSafe = 1<<53 - 1
	longest := Call{
		Model:           strings.Repeat("\u0001", 200),
		StartedAt:       maxSafe,
		DurationMS:      runtimeMaxActiveMS,
		InputTokens:     ptr[int64](maxSafe),
		OutputTokens:    ptr[int64](maxSafe),
		Failed:          false,
		MessagesOmitted: true,
		Earlier:         &Earlier{Call: CallsMax - 1, Messages: maxSafe},
		Dropped:         maxSafe,
	}
	if size := len(encode(t, longest)); size > CallRecordMaxBytes {
		t.Fatalf("the longest record takes %d bytes; bound %d", size, CallRecordMaxBytes)
	}
	if CallsMax*CallRecordMaxBytes > contract.OutputMaxBytes/2 {
		t.Fatal("the records of the most calls take more than half an output")
	}
	recorder := NewRecorder(nil)
	call := func() { recorder.Begin([]byte(`{"model":"fixture-model","input":[]}`)).End(true) }
	for range CallsMax {
		call()
	}
	if got := len(recorder.Calls()); got != CallsMax {
		t.Fatalf("recorded %d calls; want %d", got, CallsMax)
	}
	call()
	if calls := recorder.Calls(); len(calls) != 0 {
		t.Fatalf("an overflowing round reports %d calls; want none", len(calls))
	}
}

var contractCall = Call{
	Model:        "fixture-model",
	StartedAt:    1,
	DurationMS:   2,
	InputTokens:  ptr[int64](3),
	OutputTokens: nil,
	Input:        []Message{textMessage(User, "hello")},
	Output:       []Message{{Role: Assistant, Parts: []Part{{Type: ToolCallPart, ID: nil, Name: "shell", Length: 2}}}},
	Failed:       false,
}

func TestAcceptsBoundedModelCallRecords(t *testing.T) {
	t.Parallel()
	bare := WithoutMessages(contractCall)
	continued := contractCall
	continued.Earlier, continued.Dropped = &Earlier{Call: 0, Messages: 3}, 2
	for name, calls := range map[string][]Call{
		"one call":            {contractCall},
		"bare then full":      {bare, contractCall},
		"continued from bare": {bare, continued},
	} {
		if err := Validate(calls); err != nil {
			t.Fatalf("%s: %v", name, err)
		}
	}
}

func TestRejectsReasoningPartsAndRecordsPastTheirBounds(t *testing.T) {
	t.Parallel()
	with := func(change func(*Call)) Call {
		call := contractCall
		change(&call)
		return call
	}
	many := func(n int, call Call) []Call {
		calls := make([]Call, n)
		for i := range calls {
			calls[i] = call
		}
		return calls
	}
	inputs := make([]Message, CallMessagesMax+1)
	for i := range inputs {
		inputs[i] = contractCall.Input[0]
	}
	files := func(n int, path string) []File {
		list := make([]File, n)
		for i := range list {
			list[i] = File{Path: path, Change: Updated, Added: 1}
		}
		return list
	}
	patch := func(part Part) []Call {
		return []Call{with(func(c *Call) { c.Output = []Message{{Role: Assistant, Parts: []Part{part}}} })}
	}
	for name, calls := range map[string][]Call{
		"reasoning part": {with(func(c *Call) {
			c.Output = []Message{{Role: Assistant, Parts: []Part{{Type: "reasoning", Length: 4}}}}
		})},
		"too many calls": many(CallsMax+1, contractCall),
		"negative length": {with(func(c *Call) {
			c.Input = []Message{{Role: User, Parts: []Part{{Type: TextPart, Length: -1}}}}
		})},
		"too many files":    patch(Part{Type: ToolCallPart, Name: "apply_patch", Files: files(ChangedFilesMax+1, "a.txt")}),
		"path too long":     patch(Part{Type: ToolCallPart, Name: "apply_patch", Files: files(1, strings.Repeat("p", PathMax+1))}),
		"empty path":        patch(Part{Type: ToolCallPart, Name: "apply_patch", Files: files(1, "")}),
		"exit code range":   patch(Part{Type: ToolCallResponsePart, ExitCode: ptr[int64](1 << 33)}),
		"too many messages": {with(func(c *Call) { c.Input = inputs })},
		// A call marked as without messages carries none.
		"omitted with messages": {with(func(c *Call) { c.MessagesOmitted = true })},
		// A call's earlier messages are in an earlier call of the round.
		"earlier is itself":    {with(func(c *Call) { c.Earlier = &Earlier{Call: 0, Messages: 1} })},
		"earlier is later":     {contractCall, with(func(c *Call) { c.Earlier = &Earlier{Call: 1, Messages: 1} })},
		"earlier with nothing": {contractCall, with(func(c *Call) { c.Earlier = &Earlier{Call: 0, Messages: 0} })},
	} {
		if err := Validate(calls); err == nil {
			t.Fatalf("%s: accepted", name)
		}
	}
}
