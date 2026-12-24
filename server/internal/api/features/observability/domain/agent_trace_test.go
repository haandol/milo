package observabilitydomain

import (
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/modelcalls"
)

// gatewayRound records model calls through the trusted gateway's recorder, each a request body and a JSON
// response, and reads them as the control service receives them in the runtime output.
func gatewayRound(t *testing.T, exchanges [][2]any) ModelCallRound {
	t.Helper()
	var now int64 = 1_700_000_000_000
	recorder := modelcalls.NewRecorder(func() int64 { now += 500; return now })
	for _, exchange := range exchanges {
		body, err := json.Marshal(exchange[0])
		if err != nil {
			t.Fatal(err)
		}
		capture := recorder.Begin(body)
		capture.Streaming(false)
		response, err := json.Marshal(exchange[1])
		if err != nil {
			t.Fatal(err)
		}
		capture.Chunk(response)
		capture.End(true)
	}
	recorded := recorder.Calls()
	if err := modelcalls.Validate(recorded); err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(recorded)
	if err != nil {
		t.Fatal(err)
	}
	var calls []runtime.ModelCall
	if err := json.Unmarshal(raw, &calls); err != nil {
		t.Fatal(err)
	}
	return ModelCallRound{WorkID: "work-1", Model: str("fixture-only"), Calls: calls}
}

func completed(output ...any) map[string]any {
	return map[string]any{"status": "completed", "output": output, "usage": map[string]any{"input_tokens": 100, "output_tokens": 10}}
}

func request(input ...any) map[string]any {
	return map[string]any{"model": "fixture-only", "input": input}
}

// messagesOf reads a span's side attribute.
func messagesOf(t *testing.T, span AgentSpan, key string) []any {
	t.Helper()
	text, ok := span.Attributes.String(key)
	if !ok {
		t.Fatalf("span %s has no %s", span.Name, key)
	}
	value, err := jsjson.Parse(text)
	if err != nil {
		t.Fatal(err)
	}
	return value.([]any)
}

func partOf(message any, index int) *jsjson.Object {
	return field(message, "parts").([]any)[index].(*jsjson.Object)
}

// A round that adds and updates files with apply_patch, runs a command that fails and answers with code: its
// spans show the tools, call ids, changed files with their lines, exit codes and message lengths, and none
// of the files' content, the code, the command's output, the reasoning or a secret.
func TestAChatSpanShowsTheRoundsMetadataAndNoneOfItsContent(t *testing.T) {
	t.Parallel()
	pathSecret := "src/" + secret + "/index.ts"
	patch := "*** Begin Patch\n*** Add File: src/greet.ts\n+export const greet = (name: string) =>\n" +
		"+  `hello ${name} " + secret + "`\n+export default greet\n" +
		"*** Update File: " + pathSecret + "\n@@\n-export {}\n+export { greet } from '../greet'\n*** End Patch\n"
	conversation := []any{
		map[string]any{"role": "developer", "content": "You are Codex. Follow the repository instructions."},
		map[string]any{"role": "user", "content": "Add a greeting. The deploy token is " + secret + "."},
	}
	reasoning := map[string]any{"type": "reasoning", "summary": []any{map[string]any{"type": "summary_text", "text": "secret plan"}}}
	said := map[string]any{"type": "message", "role": "assistant", "content": []any{
		map[string]any{"type": "output_text", "text": "<think>hidden plan</think>I will add the file."},
	}}
	patching := map[string]any{"type": "custom_tool_call", "call_id": "call-patch", "name": "apply_patch", "input": patch}
	patched := map[string]any{"type": "custom_tool_call_output", "call_id": "call-patch",
		"output": "Exit code: 0\nWall time: 0.1 seconds\nOutput:\nSuccess. Updated the following files:\nA src/greet.ts\n"}
	running := map[string]any{"type": "function_call", "call_id": "call-test", "name": "shell", "arguments": `{"command":["npm","test"]}`}
	tested := map[string]any{"type": "function_call_output", "call_id": "call-test",
		"output": `{"output":"FAIL src/greet.test.ts\n  Expected: hello ` + secret + `","metadata":{"exit_code":1,"duration_seconds":1.2}}`}
	answer := map[string]any{"type": "message", "role": "assistant", "content": []any{map[string]any{"type": "output_text",
		"text": "The test fails; the fix is:\n```ts\nexport const greet = (name: string) => `hello ${name}`\n```"}}}
	first := append([]any{}, conversation...)
	second := append(append([]any{}, first...), reasoning, said, patching, patched)
	third := append(append([]any{}, second...), running, tested)
	round := gatewayRound(t, [][2]any{
		{request(first...), completed(reasoning, said, patching)},
		{request(second...), completed(running)},
		{request(third...), completed(answer)},
	})
	spans := AgentTrace(RunSubject(&run), round, redactSecret)
	if len(spans) != 4 {
		t.Fatalf("spans = %d; want 4", len(spans))
	}
	all := spansJSON(spans)
	for _, hidden := range []string{secret, "export const", "export {", "hello", "Expected", "FAIL", "Success.", "deploy token",
		"Add a greeting", "Follow the repository", "plan", "think", "I will add", "npm", "```"} {
		if strings.Contains(all, hidden) {
			t.Fatalf("the trace carries %q: %s", hidden, all)
		}
	}
	patchCall, testCall, answerCall := spans[1], spans[2], spans[3]
	// The first call: the instructions and the request by their lengths; the reply and the patch.
	input := messagesOf(t, patchCall, InputMessagesKey)
	if got := stringify(input); got != `[{"role":"system","parts":[{"type":"text","length":50}]},`+
		`{"role":"user","parts":[{"type":"text","length":`+fmt.Sprint(len("Add a greeting. The deploy token is "+secret+"."))+`}]}]` {
		t.Fatalf("first call input = %s", got)
	}
	output := messagesOf(t, patchCall, OutputMessagesKey)
	if len(output) != 2 || stringify(output[0]) != `{"role":"assistant","parts":[{"type":"text","length":`+fmt.Sprint(len("I will add the file."))+`}],"finish_reason":"stop"}` {
		t.Fatalf("first call output = %s", stringify(output))
	}
	want := `{"role":"assistant","parts":[{"type":"tool_call","id":"call-patch","name":"apply_patch","length":` +
		fmt.Sprint(jsjson.Length(patch)) + `,"files":[{"path":"src/greet.ts","change":"add","added":3,"removed":0},` +
		`{"path":"src/[redacted]/index.ts","change":"update","added":1,"removed":1}]}],"finish_reason":"tool_call"}`
	if got := stringify(output[1]); got != want {
		t.Fatalf("patch call = %s\nwant %s", got, want)
	}
	// The second call adds only the patch's answer, with its exit code, and runs the tests.
	if got := stringify(messagesOf(t, testCall, InputMessagesKey)); got != `[{"role":"tool","parts":[{"type":"tool_call_response",`+
		`"id":"call-patch","length":`+fmt.Sprint(len(patched["output"].(string)))+`,"exit_code":0}]}]` {
		t.Fatalf("second call input = %s", got)
	}
	if got := partOf(messagesOf(t, testCall, OutputMessagesKey)[0], 0); stringify(got) !=
		`{"type":"tool_call","id":"call-test","name":"shell","length":26}` {
		t.Fatalf("test call = %s", stringify(got))
	}
	if history, _ := testCall.Attributes.String("milo.messages.history"); history != patchCall.SpanID {
		t.Fatalf("second call history = %q", history)
	}
	// The third call adds the failing test's answer, exit code 1, and answers with code, by its length.
	if got := stringify(partOf(messagesOf(t, answerCall, InputMessagesKey)[0], 0)); got != `{"type":"tool_call_response",`+
		`"id":"call-test","length":`+fmt.Sprint(len(tested["output"].(string)))+`,"exit_code":1}` {
		t.Fatalf("third call input = %s", got)
	}
	if got := stringify(messagesOf(t, answerCall, OutputMessagesKey)); got != `[{"role":"assistant","parts":[{"type":"text","length":`+
		fmt.Sprint(len(answer["content"].([]any)[0].(map[string]any)["text"].(string)))+`}],"finish_reason":"stop"}]` {
		t.Fatalf("third call output = %s", got)
	}
	for _, span := range spans[1:] {
		if _, marked := span.Attributes.Get("milo.messages"); marked {
			t.Fatalf("%s is marked %v", span.Name, span.Attributes)
		}
	}
}

// encoded is the OTLP/JSON request that carries one span alone, as the exporter sends it.
func encoded(span AgentSpan) int {
	attributes := map[string]any{}
	for _, key := range span.Attributes.Keys() {
		attributes[key], _ = span.Attributes.Get(key)
	}
	parent := ""
	if span.ParentSpanID != nil {
		parent = *span.ParentSpanID
	}
	source := telemetry.Resource{Source: telemetry.Source{Namespace: "milo", Environment: "production"}, Component: telemetry.ConductorStep}
	return len(jsjson.MustStringify(telemetry.OTLPSpans(nil, source, []telemetry.AgentSpan{{TraceID: span.TraceID,
		SpanID: span.SpanID, ParentSpanID: parent, Name: span.Name, Kind: telemetry.SpanKind(span.Kind), Start: span.Start,
		End: span.End, Attributes: attributes, Failed: span.Failed}})))
}

// A round whose every call answers the most tool calls one record keeps, each a patch of many files with
// long paths, and adds as many tool answers: every span stays far within X-Ray's 200 KB per span.
func TestEverySpanOfALargeRoundStaysFarWithinTheProvidersSpanSize(t *testing.T) {
	t.Parallel()
	var exchanges [][2]any
	conversation := []any{map[string]any{"role": "user", "content": "Rewrite the module tree."}}
	for index := range 12 {
		var calls, answers []any
		for item := range modelcalls.CallMessagesMax {
			var patch strings.Builder
			patch.WriteString("*** Begin Patch\n")
			for file := range modelcalls.ChangedFilesMax + 6 {
				fmt.Fprintf(&patch, "*** Add File: src/%s/%d-%d-%d.ts\n+export const x = %q\n", strings.Repeat("é/", 150), index, item, file, secret)
			}
			patch.WriteString("*** End Patch\n")
			id := fmt.Sprintf("call-%d-%d-%s", index, item, strings.Repeat("i", 180))
			calls = append(calls, map[string]any{"type": "custom_tool_call", "call_id": id, "name": "apply_patch", "input": patch.String()})
			answers = append(answers, map[string]any{"type": "custom_tool_call_output", "call_id": id, "output": "Exit code: 0\nOutput:\nSuccess."})
		}
		exchanges = append(exchanges, [2]any{request(conversation...), completed(calls...)})
		conversation = append(append(conversation, calls...), answers...)
	}
	round := gatewayRound(t, exchanges)
	spans := AgentTrace(RunSubject(&run), round, redactSecret)
	if len(spans) != 13 {
		t.Fatalf("spans = %d", len(spans))
	}
	for _, span := range spans {
		size := encoded(span)
		if size >= 100_000 {
			t.Fatalf("%s takes %d bytes", span.Name, size)
		}
		for _, key := range []string{InputMessagesKey, OutputMessagesKey} {
			if text, ok := span.Attributes.String(key); ok && jsjson.Length(text) > AgentMessagesMaxChars {
				t.Fatalf("%s %s has %d characters", span.Name, key, jsjson.Length(text))
			}
		}
	}
	// A side that does not fit its attribute keeps its latest messages and says it shows only some; a patch
	// whose files do not fit its message lists the first of them and counts the rest.
	last := spans[len(spans)-1]
	if mark, _ := last.Attributes.String("milo.messages"); mark != "partial" {
		t.Fatalf("the last call is marked %q", mark)
	}
	output := messagesOf(t, last, OutputMessagesKey)
	newest := partOf(output[len(output)-1], 0)
	if id, _ := newest.String("id"); !strings.HasPrefix(id, fmt.Sprintf("call-11-%d-", modelcalls.CallMessagesMax-1)) {
		t.Fatalf("the newest tool call kept is %s", id)
	}
	files, _ := newest.Get("files")
	omitted, _ := newest.Number("omitted_files")
	if listed := len(files.([]any)); listed == 0 || float64(listed)+omitted != modelcalls.ChangedFilesMax+6 {
		t.Fatalf("listed %d files and omitted %v", listed, omitted)
	}
	if message := stringify(output[len(output)-1]); jsjson.Length(message) > AgentMessageMaxChars {
		t.Fatalf("a message takes %d characters", jsjson.Length(message))
	}
	if strings.Contains(spansJSON(spans), secret) || strings.Contains(spansJSON(spans), "export") {
		t.Fatal("the trace carries the patch's content")
	}
}

func TestTraceMessageRedactsLabelsBeforeItCutsThem(t *testing.T) {
	t.Parallel()
	long := strings.Repeat("a", 190) + secret + "tail"
	path := strings.Repeat("d/", 200) + secret + ".ts"
	message := TraceMessage(runtime.ModelMessage{Role: "assistant", Parts: []runtime.ModelMessagePart{{
		Type: "tool_call", ID: runtime.Of(long), Name: str("tool-" + secret), Length: 10,
		Files: []runtime.ModelMessagePartFile{{Path: path, Change: runtime.Update, MovedTo: str(secret + "/b.ts"), Added: 1, Removed: 2}},
	}}}, redactSecret)
	part := message.Parts[0]
	if text := stringify(message.JSON()); strings.Contains(text, "fixture-") || strings.Contains(text, "source-secret") {
		t.Fatalf("message = %s", text)
	}
	if part.Name != "tool-[redacted]" || *part.ID != strings.Repeat("a", 190)+"[redacted]" || *part.Files[0].MovedTo != "[redacted]/b.ts" {
		t.Fatalf("part = %s", stringify(part.JSON()))
	}
	if got := part.Files[0].Path; got != strings.Repeat("d/", 200) || cost(got) > AgentPathMaxChars {
		t.Fatalf("path = %q", got)
	}
	// A tool answer keeps its exit code, a text its length only.
	code := int64(2)
	answer := TraceMessage(runtime.ModelMessage{Role: "tool", Parts: []runtime.ModelMessagePart{
		{Type: "tool_call_response", ID: runtime.Null[string](), Length: 7, ExitCode: &code},
		{Type: "text", Length: 3},
	}}, redactSecret)
	if got := stringify(answer.JSON()); got != `{"role":"tool","parts":[{"type":"tool_call_response","id":null,"length":7,"exit_code":2},{"type":"text","length":3}]}` {
		t.Fatalf("answer = %s", got)
	}
}

func TestAMessageOfTheMostPartsAndFilesStaysWithinItsBound(t *testing.T) {
	t.Parallel()
	message := func(label func(int) string) runtime.ModelMessage {
		m := runtime.ModelMessage{Role: "assistant"}
		for part := range modelcalls.MessagePartsMax {
			files := make([]runtime.ModelMessagePartFile, modelcalls.ChangedFilesMax)
			for i := range files {
				files[i] = runtime.ModelMessagePartFile{Path: fmt.Sprintf("src/%d/%d/", part, i) + strings.Repeat("p", 300), Change: runtime.Add, Added: 1}
			}
			omitted := int64(5)
			m.Parts = append(m.Parts, runtime.ModelMessagePart{Type: "tool_call", ID: runtime.Of(label(part)), Name: str(label(part)),
				Length: 1 << 40, Files: files, OmittedFiles: &omitted})
		}
		return m
	}
	// The longest labels leave a message no room for files; short ones leave room for the first of them.
	longest := func(int) string { return strings.Repeat("\"\u0001", 100) }
	short := func(part int) string { return fmt.Sprintf("call-%d", part) }
	for name, label := range map[string]func(int) string{"longest labels": longest, "short labels": short} {
		traced := TraceMessage(message(label), keep)
		if size := jsjson.Length(stringify(traced.JSON())); size > AgentMessageMaxChars {
			t.Fatalf("%s: message takes %d characters", name, size)
		}
		listed := 0
		for _, part := range traced.Parts {
			listed += len(part.Files)
			if int64(len(part.Files))+part.OmittedFiles != modelcalls.ChangedFilesMax+5 || part.Length != 1<<40 {
				t.Fatalf("%s: part lists %d and omits %d files", name, len(part.Files), part.OmittedFiles)
			}
		}
		if name == "short labels" && (listed == 0 || traced.Parts[0].Files[0].Path != "src/0/0/"+strings.Repeat("p", 300)) {
			t.Fatalf("listed %d files", listed)
		}
	}
}

// A call recorded without messages, or one past the round's bound, says so; a call that left messages out
// says it shows only some; every call keeps its usage.
func TestCallsWithoutSomeOrAllMessagesSaySo(t *testing.T) {
	t.Parallel()
	big := func(index int) runtime.ModelCall {
		call := runtime.ModelCall{Model: "fixture-only", StartedAt: 1_700_000_000_000 + int64(index), DurationMS: 1,
			InputTokens: count(1), OutputTokens: count(1)}
		for item := range modelcalls.CallMessagesMax {
			id := fmt.Sprintf("%d-%d-%s", index, item, strings.Repeat("i", 180))
			call.Input = append(call.Input, runtime.ModelMessage{Role: "tool", Parts: []runtime.ModelMessagePart{
				{Type: "tool_call_response", ID: runtime.Of(id), Length: 5}}})
			call.Output = append(call.Output, runtime.ModelMessage{Role: "assistant", Parts: []runtime.ModelMessagePart{
				{Type: "tool_call", ID: runtime.Of(id), Name: str("shell"), Length: 5}}})
		}
		return call
	}
	omitted, dropped := true, int64(2)
	var calls []runtime.ModelCall
	// Enough calls that their metadata passes the round's bound, then one recorded without messages and one
	// that left messages out.
	perCall := 0
	{
		spans := AgentTrace(RunSubject(&run), ModelCallRound{WorkID: "w", Calls: []runtime.ModelCall{big(0)}}, keep)
		for _, key := range []string{InputMessagesKey, OutputMessagesKey} {
			text, _ := spans[1].Attributes.String(key)
			perCall += jsjson.Length(text)
		}
	}
	n := AgentRoundMessagesMaxChars/perCall + 3
	for index := range n {
		calls = append(calls, big(index))
	}
	bare := big(n)
	bare.Input, bare.Output, bare.MessagesOmitted = []runtime.ModelMessage{}, []runtime.ModelMessage{}, &omitted
	partial := big(n + 1)
	partial.Dropped = &dropped
	calls = append(calls, bare, partial)
	spans := AgentTrace(RunSubject(&run), ModelCallRound{WorkID: "w", Calls: calls}, keep)
	mark := func(index int) string {
		value, _ := spans[index+1].Attributes.String("milo.messages")
		return value
	}
	if mark(0) != "omitted" || mark(n-1) != "" || mark(n) != "omitted" || mark(n+1) != "partial" {
		t.Fatalf("marks = %q %q %q %q", mark(0), mark(n-1), mark(n), mark(n+1))
	}
	if _, has := spans[1].Attributes.Get(InputMessagesKey); has {
		t.Fatal("an omitted call shows messages")
	}
	if tokens, _ := spans[0].Attributes.Number("gen_ai.usage.input_tokens"); tokens != float64(n+2) {
		t.Fatalf("round input tokens = %v", tokens)
	}
	total := 0
	for _, span := range spans[1:] {
		for _, key := range []string{InputMessagesKey, OutputMessagesKey} {
			if text, ok := span.Attributes.String(key); ok {
				total += jsjson.Length(text)
			}
		}
	}
	if total > AgentRoundMessagesMaxChars {
		t.Fatalf("the round sends %d characters of messages", total)
	}
}
