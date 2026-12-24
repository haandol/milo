package modelcalls

import (
	"fmt"
	"reflect"
	"strings"
	"testing"
)

// The recorder's side of the agent-trace cases: what the trusted gateway records for long, wide and
// Codex-like rounds. How the control service turns these records into spans is the trace's own concern.

const secret = "fixture-source-secret"

func ticking(start, step int64) func() int64 {
	now := start
	return func() int64 { now += step; return now }
}

func ids(side []Message) []string {
	var result []string
	for _, m := range side {
		result = append(result, *m.Parts[0].ID)
	}
	return result
}

func TestRecordsEveryCallOfAVeryLongRoundWithTheMetadataOfEachMessage(t *testing.T) {
	t.Parallel()
	// Many calls, each adding a long message and a short answer: the round keeps every call's messages, as
	// their lengths, whatever their text.
	recorder := NewRecorder(ticking(1_700_000_000_000, 50))
	const calls = 400
	for index := range calls {
		head := fmt.Sprintf("turn %d token=%s ", index, secret)
		answer(t, recorder,
			map[string]any{"model": "fixture-only", "input": []any{
				map[string]any{"role": "user", "content": head + strings.Repeat("x", 40_000)},
			}},
			map[string]any{"status": "completed", "output": []any{
				map[string]any{"type": "message", "role": "assistant", "content": []any{
					map[string]any{"type": "output_text", "text": fmt.Sprintf("answer %d", index)},
				}},
			}, "usage": map[string]any{"input_tokens": 10, "output_tokens": 1}}, true)
	}
	recorded := recorder.Calls()
	if len(recorded) != calls {
		t.Fatalf("recorded %d calls; want %d", len(recorded), calls)
	}
	for index, call := range recorded {
		if call.Model != "fixture-only" || *call.InputTokens != 10 || *call.OutputTokens != 1 || call.DurationMS != 50 {
			t.Fatalf("call %d = %+v", index, call)
		}
		head := fmt.Sprintf("turn %d token=%s ", index, secret)
		if call.MessagesOmitted || call.Input[0].Parts[0].Length != int64(len(head)+40_000) ||
			call.Output[0].Parts[0].Length != int64(len(fmt.Sprintf("answer %d", index))) {
			t.Fatalf("call %d messages = %s", index, encode(t, call))
		}
	}
	absent(t, recorded, secret, "xxx", "answer")
	valid(t, recorded)
}

func TestRecordsEachCallsNewMessagesAndEveryToolCallOfACodexLikeRound(t *testing.T) {
	t.Parallel()
	for _, round := range []struct{ calls, toolChars int }{{30, 4_000}, {60, 4_000}, {60, 12_000}} {
		t.Run(fmt.Sprintf("%d calls with %d-character tool answers", round.calls, round.toolChars), func(t *testing.T) {
			t.Parallel()
			// A Codex-like round: every request sends the conversation again, with each tool's answer added.
			recorder := NewRecorder(ticking(1_700_000_000_000, 1_000))
			conversation := []any{
				map[string]any{"role": "developer", "content": "You are Codex. Follow the repository instructions."},
				map[string]any{"role": "user", "content": "Fix the spelling in the guide and keep the tests green."},
			}
			for index := range round.calls {
				read := map[string]any{
					"type":      "function_call",
					"call_id":   fmt.Sprintf("call-%d", index),
					"name":      "shell",
					"arguments": string(encode(t, map[string]any{"command": []string{"cat", fmt.Sprintf("src/module-%d.ts", index)}})),
				}
				answer(t, recorder, map[string]any{"model": "fixture-only", "input": conversation},
					map[string]any{"status": "completed", "output": []any{read},
						"usage": map[string]any{"input_tokens": 100 + index, "output_tokens": 10}}, true)
				conversation = append(conversation, read, map[string]any{
					"type":    "function_call_output",
					"call_id": fmt.Sprintf("call-%d", index),
					"output":  fmt.Sprintf("// module %d token=%s\n", index, secret) + strings.Repeat("x", round.toolChars),
				})
			}
			calls := recorder.Calls()
			if len(calls) != round.calls {
				t.Fatalf("recorded %d calls; want %d", len(calls), round.calls)
			}
			for index, call := range calls {
				// Every call keeps its model, usage and duration, and all of its messages.
				if call.Model != "fixture-only" || *call.InputTokens != int64(100+index) || *call.OutputTokens != 10 || call.DurationMS != 1_000 {
					t.Fatalf("call %d = %+v", index, call)
				}
				if call.MessagesOmitted || call.Dropped != 0 {
					t.Fatalf("call %d left messages out", index)
				}
				arguments := string(encode(t, map[string]any{"command": []string{"cat", fmt.Sprintf("src/module-%d.ts", index)}}))
				if part := call.Output[0].Parts[0]; part.Name != "shell" || part.Length != int64(len(arguments)) || *part.ID != fmt.Sprintf("call-%d", index) {
					t.Fatalf("call %d tool call = %+v", index, part)
				}
				if index == 0 {
					// The first call adds the instructions and the request; it repeats no earlier call.
					if len(call.Input) != 2 || call.Input[0].Role != System || call.Input[1].Role != User || call.Earlier != nil {
						t.Fatalf("first call = %+v", call)
					}
					continue
				}
				// A later call adds only the tool answer; its earlier conversation is the previous call's.
				if len(call.Input) != 1 || call.Input[0].Role != Tool || *call.Input[0].Parts[0].ID != fmt.Sprintf("call-%d", index-1) {
					t.Fatalf("call %d input = %+v", index, call.Input)
				}
				if got, want := call.Input[0].Parts[0].Length, int64(len(fmt.Sprintf("// module %d token=%s\n", index-1, secret))+round.toolChars); got != want {
					t.Fatalf("call %d tool answer length = %d; want %d", index, got, want)
				}
				// Its request repeats the previous call's request and tool call: the instructions, the request and
				// two messages per earlier call, but the last answer.
				if want := (&Earlier{Call: int64(index - 1), Messages: int64(2*index + 1)}); !reflect.DeepEqual(call.Earlier, want) {
					t.Fatalf("call %d earlier = %+v; want %+v", index, call.Earlier, want)
				}
			}
			absent(t, calls, secret, "src/module", "xxx")
			valid(t, calls)
		})
	}
}

// wideRound records a 10-call Codex-like round whose fourth call reads width files at once; every request
// sends the conversation again.
func wideRound(t *testing.T, width, answerChars int) []Call {
	recorder := NewRecorder(ticking(1_700_000_000_000, 1_000))
	conversation := []any{
		map[string]any{"role": "developer", "content": "You are Codex. Follow the repository instructions."},
		map[string]any{"role": "user", "content": "Fix the spelling in the guide and keep the tests green."},
	}
	for index := range 10 {
		n := 1
		if index == 3 {
			n = width
		}
		var reads []any
		for item := range n {
			reads = append(reads, map[string]any{
				"type":      "function_call",
				"call_id":   fmt.Sprintf("call-%d-%d", index, item),
				"name":      "shell",
				"arguments": string(encode(t, map[string]any{"command": []string{"cat", fmt.Sprintf("src/module-%d-%d.ts", index, item)}})),
			})
		}
		answer(t, recorder, map[string]any{"model": "fixture-only", "input": conversation},
			map[string]any{"status": "completed", "output": reads,
				"usage": map[string]any{"input_tokens": 100, "output_tokens": 10}}, true)
		conversation = append(conversation, reads...)
		for _, read := range reads {
			id := read.(map[string]any)["call_id"].(string)
			conversation = append(conversation, map[string]any{
				"type":    "function_call_output",
				"call_id": id,
				"output":  fmt.Sprintf("// answer %s token=%s\n", id, secret) + strings.Repeat("x", answerChars),
			})
		}
	}
	return recorder.Calls()
}

func TestRecordsEveryToolCallAndAnswerOfACallThatReadsManyFilesAtOnce(t *testing.T) {
	t.Parallel()
	for _, round := range []struct{ width, chars int }{{3, 6_000}, {4, 6_000}, {6, 6_000}, {6, 1_000}, {CallMessagesMax, 6_000}} {
		t.Run(fmt.Sprintf("%d files of %d characters", round.width, round.chars), func(t *testing.T) {
			t.Parallel()
			calls := wideRound(t, round.width, round.chars)
			if len(calls) != 10 {
				t.Fatalf("recorded %d calls; want 10", len(calls))
			}
			// An ordinary round loses no message, however many one call adds or answers at once.
			for index, call := range calls {
				if call.MessagesOmitted || call.Dropped != 0 {
					t.Fatalf("call %d left messages out", index)
				}
			}
			var want []string
			for item := range round.width {
				want = append(want, fmt.Sprintf("call-3-%d", item))
			}
			// The fourth call's response makes every read; the fifth call adds every answer, in order, whole.
			if got := ids(calls[3].Output); !reflect.DeepEqual(got, want) {
				t.Fatalf("fourth call reads = %v; want %v", got, want)
			}
			for item, read := range calls[3].Output {
				arguments := string(encode(t, map[string]any{"command": []string{"cat", fmt.Sprintf("src/module-3-%d.ts", item)}}))
				if read.Parts[0].Length != int64(len(arguments)) {
					t.Fatalf("read %d = %+v", item, read.Parts[0])
				}
			}
			if got := ids(calls[4].Input); !reflect.DeepEqual(got, want) {
				t.Fatalf("fifth call answers = %v; want %v", got, want)
			}
			for _, answer := range calls[4].Input {
				part := answer.Parts[0]
				head := fmt.Sprintf("// answer %s token=%s\n", *part.ID, secret)
				if part.Length != int64(len(head)+round.chars) {
					t.Fatalf("answer %s has length %d", *part.ID, part.Length)
				}
			}
			// Every other call still adds the one answer it was sent.
			for _, index := range []int{1, 2, 3, 5, 6, 7, 8, 9} {
				if got, want := ids(calls[index].Input), []string{fmt.Sprintf("call-%d-0", index-1)}; !reflect.DeepEqual(got, want) {
					t.Fatalf("call %d input = %v; want %v", index, got, want)
				}
			}
			absent(t, calls, secret, "src/module", "xxx")
			valid(t, calls)
		})
	}
}

func TestRecordsEveryToolCallOfAResponseThatWritesManyPatchesAtOnce(t *testing.T) {
	t.Parallel()
	for _, count := range []int{4, CallMessagesMax} {
		t.Run(fmt.Sprintf("%d patches", count), func(t *testing.T) {
			t.Parallel()
			recorder := NewRecorder(ticking(1_700_000_000_000, 1_000))
			var patches []any
			var want []string
			for item := range count {
				id := fmt.Sprintf("patch-%d", item)
				want = append(want, id)
				patches = append(patches, map[string]any{
					"type":    "function_call",
					"call_id": id,
					"name":    "apply_patch",
					"arguments": string(encode(t, map[string]any{"input": fmt.Sprintf("*** Begin Patch\n*** Add File: src/fix-%d.ts\n", item) +
						strings.Repeat("+const p = 1\n", 300) + "*** End Patch\n"})),
				})
			}
			answer(t, recorder,
				map[string]any{"model": "fixture-only", "input": []any{map[string]any{"role": "user", "content": "Apply the fixes."}}},
				map[string]any{"status": "completed", "output": patches, "usage": map[string]any{"input_tokens": 10, "output_tokens": 10}}, true)
			call := recorder.Calls()[0]
			if call.Dropped != 0 || call.MessagesOmitted {
				t.Fatalf("call left messages out: %+v", call)
			}
			if got := ids(call.Output); !reflect.DeepEqual(got, want) {
				t.Fatalf("tool calls = %v; want %v", got, want)
			}
			for item, message := range call.Output {
				part := message.Parts[0]
				want := []File{{Path: fmt.Sprintf("src/fix-%d.ts", item), Change: Added, Added: 300}}
				if part.Type != ToolCallPart || part.Name != "apply_patch" || !reflect.DeepEqual(part.Files, want) {
					t.Fatalf("tool call %d = %+v", item, part)
				}
			}
			absent(t, []Call{call}, "const p")
		})
	}
}

func TestKeepsTheLatestMessagesOfASideThatHasMoreOfAResponseAsOfARequest(t *testing.T) {
	t.Parallel()
	recorded := func(input, output []any) Call {
		recorder := NewRecorder(nil)
		answer(t, recorder, map[string]any{"model": "fixture-only", "input": input},
			map[string]any{"status": "completed", "output": output, "usage": map[string]any{"input_tokens": 1, "output_tokens": 1}}, true)
		return recorder.Calls()[0]
	}
	width := CallMessagesMax + 4
	var reads, answers []any
	var all []string
	for item := range width {
		id := fmt.Sprintf("call-%d", item)
		all = append(all, id)
		reads = append(reads, map[string]any{
			"type": "function_call", "call_id": id, "name": "shell",
			"arguments": string(encode(t, map[string]any{"command": []string{"cat", fmt.Sprintf("src/file-%d.ts", item)}})),
		})
		answers = append(answers, map[string]any{"type": "function_call_output", "call_id": id, "output": "answer " + id})
	}
	latestIDs := all[len(all)-CallMessagesMax:]
	user := map[string]any{"role": "user", "content": "Read the files."}
	// A response making more tool calls than one side keeps keeps its latest ones, its last tool call included.
	response := recorded([]any{user}, reads)
	if response.Dropped != 4 {
		t.Fatalf("response dropped %d; want 4", response.Dropped)
	}
	if got := ids(response.Output); !reflect.DeepEqual(got, latestIDs) {
		t.Fatalf("response keeps %v; want %v", got, latestIDs)
	}
	// A request adding more tool answers than one side keeps keeps its latest ones in the same way.
	request := recorded(append([]any{user}, answers...), []any{})
	if request.Dropped != 5 {
		t.Fatalf("request dropped %d; want 5", request.Dropped)
	}
	if got := ids(request.Input); !reflect.DeepEqual(got, latestIDs) {
		t.Fatalf("request keeps %v; want %v", got, latestIDs)
	}
}

func TestRecordsStructuredToolArgumentsAsJavaScriptSerializesThem(t *testing.T) {
	t.Parallel()
	recorder := NewRecorder(nil)
	capture := recorder.Begin([]byte(`{"model":"fixture-model","input":[` +
		`{"type":"local_shell_call","id":"shell-1","action":{"b":1.0,"2":true,"a":[1e21,0.000001,1e-7,"<é>\u0001"],"1":null}},` +
		`{"role":"assistant","content":"<THINK>plan</think>kept<reasoning>unclosed"}]}`))
	capture.End(true)
	call := recorder.Calls()[0]
	part := call.Input[0].Parts[0]
	if part.Name != "local_shell" || *part.ID != "shell-1" {
		t.Fatalf("shell call = %+v", part)
	}
	// The length of the arguments as JavaScript serializes them.
	if want := `{"1":null,"2":true,"b":1,"a":[1e+21,0.000001,1e-7,"<é>\u0001"]}`; part.Length != int64(len([]rune(want))) {
		t.Fatalf("arguments length = %d; want %d", part.Length, len([]rune(want)))
	}
	if got := call.Input[1].Parts[0].Length; got != int64(len("kept")) {
		t.Fatalf("inline reasoning was counted: %d", got)
	}
}
