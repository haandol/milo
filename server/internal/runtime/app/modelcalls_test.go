package app

import (
	"strings"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/modelcalls"
)

func TestSendsTheModelCallsWithAnOutputOnlyWhileTheyAreValidAndTheOutputStaysWithinItsLimit(t *testing.T) {
	t.Parallel()
	inputTokens, exitCode, id, moved := int64(3), int64(1), "call-1", "src/b.ts"
	// The generated contract type cannot carry a tool call's null identifier, so this call names one.
	call := modelcalls.Call{
		Model: "fixture-model", StartedAt: 1, DurationMS: 2, InputTokens: &inputTokens,
		Input: []modelcalls.Message{
			{Role: modelcalls.User, Parts: []modelcalls.Part{{Type: modelcalls.TextPart, Length: 5}}},
			{Role: modelcalls.Tool, Parts: []modelcalls.Part{{Type: modelcalls.ToolCallResponsePart, ID: &id, Length: 40, ExitCode: &exitCode}}},
		},
		Output: []modelcalls.Message{{Role: modelcalls.Assistant, Parts: []modelcalls.Part{
			{Type: modelcalls.ToolCallPart, ID: &id, Name: "apply_patch", Length: 120, OmittedFiles: 2,
				Files: []modelcalls.File{{Path: "src/a.ts", Change: modelcalls.Updated, MovedTo: &moved, Added: 3, Removed: 1}}},
		}}},
	}
	cancelled := contract.RuntimeErrorCancelled
	output := contract.RuntimeOutput{
		Version: 1, WorkID: "work-001", InputDigest: strings.Repeat("a", 64), Revision: strings.Repeat("b", 40),
		ActiveMS: 10, Terminated: true, Error: &cancelled,
	}
	withCalls := func(calls ...modelcalls.Call) contract.RuntimeOutput {
		extended := output
		extended.ModelCalls = contractCalls(t, calls)
		return extended
	}
	same := func(got, want contract.RuntimeOutput) {
		t.Helper()
		if string(encode(t, got)) != string(encode(t, want)) {
			t.Fatalf("got %s, want %s", encode(t, got), encode(t, want))
		}
	}
	same(withModelCalls(output, []modelcalls.Call{call}, 1_000_000), withCalls(call))
	// The metadata crosses as the contract writes it: lengths, the exit code and the files a patch changes.
	if got, want := string(encode(t, withCalls(call).ModelCalls[0].Output)), `[{"parts":[{"length":120,"type":"tool_call",`+
		`"files":[{"added":3,"change":"update","movedTo":"src/b.ts","path":"src/a.ts","removed":1}],"id":"call-1",`+
		`"name":"apply_patch","omittedFiles":2}],"role":"assistant"}]`; got != want {
		t.Fatalf("output = %s\nwant %s", got, want)
	}
	same(withModelCalls(output, nil, 1_000_000), output)
	unnamed := call
	unnamed.Model = ""
	same(withModelCalls(output, []modelcalls.Call{unnamed}, 1_000_000), output)
	size := int64(len(encode(t, output)))
	same(withModelCalls(output, []modelcalls.Call{call}, size+10), output)
	// Messages give way first, oldest calls first, so that every call fits the output's limit.
	calls := make([]modelcalls.Call, 5)
	for i := range calls {
		calls[i] = call
		calls[i].StartedAt = int64(i + 1)
	}
	bare := make([]modelcalls.Call, len(calls))
	for i := range calls {
		bare[i] = modelcalls.WithoutMessages(calls[i])
	}
	fits := func(kept ...modelcalls.Call) int64 { return int64(len(encode(t, withCalls(kept...)))) }
	partly := append([]modelcalls.Call{bare[0], bare[1]}, calls[2:]...)
	same(withModelCalls(output, calls, fits(partly...)), withCalls(partly...))
	same(withModelCalls(output, calls, fits(bare...)), withCalls(bare...))
	same(withModelCalls(output, calls, fits(bare...)-1), output)
	// A record the contract cannot carry never changes the output it rides with.
	unwritable := call
	unwritable.Output = []modelcalls.Message{{Role: modelcalls.Assistant, Parts: []modelcalls.Part{{Type: "reasoning", Length: 4}}}}
	same(withModelCalls(output, []modelcalls.Call{unwritable}, 1_000_000), output)
}

func contractCalls(t *testing.T, calls []modelcalls.Call) []contract.ModelCall {
	t.Helper()
	converted, err := toContract(calls)
	if err != nil {
		t.Fatal(err)
	}
	return converted
}
