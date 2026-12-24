package modelcalls

import (
	"fmt"
	"reflect"
	"strings"
	"testing"
)

// patch is an apply_patch envelope that adds a file, updates and moves another and deletes a third.
const patch = "*** Begin Patch\n" +
	"*** Add File: src/new.ts\n" +
	"+export const token = 'fixture-source-secret'\n" +
	"+export const answer = 42\n" +
	"*** Update File: src/old.ts\n" +
	"*** Move to: src/renamed.ts\n" +
	"@@ export function greet() {\n" +
	" const name = 'world'\n" +
	"-return 'hello ' + name\n" +
	"+return `hello ${name}`\n" +
	"+// generated comment\n" +
	"\n" +
	"*** End of File\n" +
	"*** Delete File: src/gone.ts\n" +
	"*** End Patch\n"

var patched = []File{
	{Path: "src/new.ts", Change: Added, Added: 2},
	{Path: "src/old.ts", Change: Updated, MovedTo: ptr("src/renamed.ts"), Added: 2, Removed: 1},
	{Path: "src/gone.ts", Change: Deleted},
}

// toolCall records one call whose response makes the tool call, and answers it in the next call's request.
func toolCall(t *testing.T, call map[string]any, output any) (Part, Part) {
	t.Helper()
	recorder := NewRecorder(nil)
	user := map[string]any{"role": "user", "content": "Fix it."}
	answer(t, recorder, map[string]any{"model": "fixture-model", "input": []any{user}},
		map[string]any{"status": "completed", "output": []any{call}}, true)
	id, _ := call["call_id"].(string)
	kind := map[string]string{"function_call": "function_call_output", "custom_tool_call": "custom_tool_call_output",
		"local_shell_call": "local_shell_call_output"}[call["type"].(string)]
	answer(t, recorder, map[string]any{"model": "fixture-model", "input": []any{user, call,
		map[string]any{"type": kind, "call_id": id, "output": output}}},
		map[string]any{"status": "completed", "output": []any{}}, true)
	calls := recorder.Calls()
	valid(t, calls)
	absent(t, calls, secret, "export", "hello", "generated", "FAIL", "expected 42")
	return calls[0].Output[0].Parts[0], calls[1].Input[0].Parts[0]
}

func TestRecordsTheFilesAPatchChangesAndNeverItsLines(t *testing.T) {
	t.Parallel()
	arguments := string(encode(t, map[string]any{"input": patch}))
	heredoc := "apply_patch <<'EOF'\n" + patch + "EOF\n"
	for name, call := range map[string]map[string]any{
		"apply_patch tool, freeform":  {"type": "custom_tool_call", "call_id": "c1", "name": "apply_patch", "input": patch},
		"apply_patch tool, function":  {"type": "function_call", "call_id": "c1", "name": "apply_patch", "arguments": arguments},
		"shell running apply_patch":   {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": string(encode(t, map[string]any{"command": []string{"apply_patch", patch}}))},
		"shell with a heredoc":        {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": string(encode(t, map[string]any{"command": []string{"bash", "-lc", heredoc}}))},
		"local shell with a heredoc":  {"type": "local_shell_call", "call_id": "c1", "action": map[string]any{"type": "exec", "command": []string{"bash", "-lc", heredoc}}},
		"patch with CRLF line ending": {"type": "custom_tool_call", "call_id": "c1", "name": "apply_patch", "input": strings.ReplaceAll(patch, "\n", "\r\n")},
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			part, _ := toolCall(t, call, "Done!")
			if !reflect.DeepEqual(part.Files, patched) || part.OmittedFiles != 0 {
				t.Fatalf("files = %s", encode(t, part.Files))
			}
			if part.Length == 0 {
				t.Fatal("the call's length is not recorded")
			}
		})
	}
}

func TestAPatchItCannotReadHasItsLengthOnly(t *testing.T) {
	t.Parallel()
	for name, input := range map[string]string{
		"no end":           "*** Begin Patch\n*** Add File: a.txt\n+a\n",
		"unknown line":     "*** Begin Patch\n*** Update File: a.txt\nnot a hunk line\n*** End Patch",
		"added line apart": "*** Begin Patch\n*** Add File: a.txt\n context\n*** End Patch",
		"no file":          "*** Begin Patch\n*** End Patch",
		"empty path":       "*** Begin Patch\n*** Add File: \n+a\n*** End Patch",
		"lines before":     "*** Begin Patch\n+a\n*** Add File: a.txt\n*** End Patch",
		"move without":     "*** Begin Patch\n*** Add File: a.txt\n*** Move to: b.txt\n*** End Patch",
		"not a patch":      "echo hello",
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			part, _ := toolCall(t, map[string]any{"type": "custom_tool_call", "call_id": "c1", "name": "apply_patch", "input": input}, "error")
			if part.Files != nil || part.OmittedFiles != 0 || part.Length != int64(len(input)) {
				t.Fatalf("part = %s", encode(t, part))
			}
		})
	}
}

func TestListsAtMostTheBoundOfFilesAndCountsTheRestAndLongPaths(t *testing.T) {
	t.Parallel()
	var b strings.Builder
	b.WriteString("*** Begin Patch\n")
	b.WriteString("*** Add File: " + strings.Repeat("d/", PathMax/2) + "x.txt\n+x\n")
	for index := range ChangedFilesMax + 2 {
		fmt.Fprintf(&b, "*** Add File: src/file-%d.txt\n+line\n", index)
	}
	b.WriteString("*** End Patch\n")
	part, _ := toolCall(t, map[string]any{"type": "custom_tool_call", "call_id": "c1", "name": "apply_patch", "input": b.String()}, "Done!")
	if len(part.Files) != ChangedFilesMax || part.OmittedFiles != 3 {
		t.Fatalf("listed %d files, omitted %d; want %d and 3", len(part.Files), part.OmittedFiles, ChangedFilesMax)
	}
	if part.Files[0].Path != "src/file-0.txt" || part.Files[ChangedFilesMax-1].Path != fmt.Sprintf("src/file-%d.txt", ChangedFilesMax-1) {
		t.Fatalf("files = %s", encode(t, part.Files))
	}
}

func TestRecordsTheExitCodeAToolReportsAndNeverItsOutput(t *testing.T) {
	t.Parallel()
	shell := map[string]any{"type": "function_call", "call_id": "c1", "name": "shell", "arguments": `{"command":["npm","test"]}`}
	for name, c := range map[string]struct {
		output any
		want   *int64
	}{
		"structured metadata": {`{"output":"FAIL src/a.test.ts\nexpected 42","metadata":{"exit_code":1,"duration_seconds":0.5}}`, ptr[int64](1)},
		"exit code header":    {"Exit code: 2\nWall time: 0.4 seconds\nOutput:\nFAIL src/a.test.ts\n", ptr[int64](2)},
		"unified exec header": {"Chunk ID: 9f\nWall time: 0.1 seconds\nProcess exited with code 127\nOriginal token count: 4\nOutput:\nFAIL: not found\n", ptr[int64](127)},
		"negative exit code":  {"Exit code: -1\nOutput:\n", ptr[int64](-1)},
		"zero exit code":      {`{"output":"","metadata":{"exit_code":0}}`, ptr[int64](0)},
		"still running":       {"Chunk ID: 9f\nWall time: 10 seconds\nProcess running with session ID 3\nOutput:\nFAIL\n", nil},
		"code in the output":  {"Wall time: 0.1 seconds\nOutput:\nExit code: 3\nFAIL\n", nil},
		"plain answer":        {"FAIL src/a.test.ts", nil},
		"content list":        {[]any{map[string]any{"type": "input_text", "text": "Exit code: 4\nOutput:\nFAIL"}}, ptr[int64](4)},
		"structured no code":  {`{"output":"FAIL\nExit code: 5"}`, nil},
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			_, response := toolCall(t, shell, c.output)
			if !reflect.DeepEqual(response.ExitCode, c.want) || response.Type != ToolCallResponsePart || *response.ID != "c1" || response.Length == 0 {
				t.Fatalf("answer = %s", encode(t, response))
			}
		})
	}
}
