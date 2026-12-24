package factoryverification

import (
	"strings"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/process"
)

func code(value int) *int { return &value }

// ended is a check that ran to its end with exit code 1 unless the case says otherwise.
func ended(change func(*process.Result)) process.Result {
	result := process.Result{Code: code(1), Terminated: true}
	change(&result)
	return result
}

func TestReadsHowACheckEndedAsItsExclusionReason(t *testing.T) {
	cases := []struct {
		name   string
		result process.Result
		want   runtime.FactoryVerificationOutputCheckReason
	}{
		{"timed out", ended(func(r *process.Result) { r.TimedOut, r.Code = true, nil }), runtime.FactoryVerificationOutputCheckReasonTimedOut},
		{"exit 127", ended(func(r *process.Result) { r.Code, r.Stderr = code(127), "sh: 1: pytest: not found" }), runtime.ToolMissing},
		{"command not found", ended(func(r *process.Result) { r.Stderr = "bash: line 1: go: command not found" }), runtime.ToolMissing},
		{"ENOTFOUND", ended(func(r *process.Result) { r.Stderr = "getaddrinfo ENOTFOUND registry.npmjs.org" }), runtime.Network},
		{"EAI_AGAIN", ended(func(r *process.Result) { r.Stderr = "getaddrinfo EAI_AGAIN db" }), runtime.Network},
		{"connection refused", ended(func(r *process.Result) {
			r.Stdout = `psycopg2.OperationalError: connection to server at "localhost", port 5432 failed: Connection refused`
		}), runtime.Network},
		{"ENETUNREACH", ended(func(r *process.Result) { r.Stderr = "connect ENETUNREACH 127.0.0.1:6379" }), runtime.Network},
		{"could not resolve host", ended(func(r *process.Result) { r.Stderr = "curl: (6) Could not resolve host: example.com" }), runtime.Network},
		{"name resolution", ended(func(r *process.Result) { r.Stderr = "Temporary failure in name resolution" }), runtime.Network},
		{"assertion", ended(func(r *process.Result) { r.Stdout = "AssertionError: expected 1 to equal 2" }), runtime.FactoryVerificationOutputCheckReasonFailed},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := CheckExclusion(c.result); got != c.want {
				t.Fatalf("got %q, want %q", got, c.want)
			}
		})
	}
}

func TestReadsOnlyTheBoundedTailOfTheOutput(t *testing.T) {
	result := ended(func(r *process.Result) { r.Stdout = "ECONNREFUSED\n" + strings.Repeat("x", 200*1024) })
	if got := CheckExclusion(result); got != runtime.FactoryVerificationOutputCheckReasonFailed {
		t.Fatalf("got %q, want failed", got)
	}
	// The same text within the tail is read.
	result.Stdout = strings.Repeat("x", 200*1024) + "\nECONNREFUSED"
	if got := CheckExclusion(result); got != runtime.Network {
		t.Fatalf("got %q, want network", got)
	}
}

// A tail that starts inside a character reads its broken start as replacement characters, as a JavaScript
// runtime decodes the cut bytes, and the rest as it was.
func TestCutsTheTailInsideACharacterWithoutLosingTheRest(t *testing.T) {
	output := strings.Repeat("줄", OutputBytes) + "\nconnect ECONNREFUSED 127.0.0.1:5999"
	if got := tail(output); !strings.HasSuffix(got, "ECONNREFUSED 127.0.0.1:5999") || !strings.HasPrefix(got, "�") {
		t.Fatalf("unexpected tail %q...", got[:12])
	}
	if got := tail("short"); got != "short" {
		t.Fatalf("got %q", got)
	}
}

// The checks of the integration cases: a missing program, a failing check and one that needs the network, each
// with its reason, from what the isolation and the program print.
func TestExcludesAMissingProgramAFailureAndANetworkNeedEachWithItsReason(t *testing.T) {
	missing := ended(func(r *process.Result) {
		r.Stderr = "bwrap: execvp not-installed-anywhere: No such file or directory\n"
	})
	failing := ended(func(r *process.Result) { r.Code = code(2) })
	database := ended(func(r *process.Result) { r.Stderr = "Error: connect ECONNREFUSED 127.0.0.1:5999\n" })
	for _, c := range []struct {
		result process.Result
		want   runtime.FactoryVerificationOutputCheckReason
	}{
		{missing, runtime.ToolMissing},
		{failing, runtime.FactoryVerificationOutputCheckReasonFailed},
		{database, runtime.Network},
	} {
		if got := CheckExclusion(c.result); got != c.want {
			t.Fatalf("got %q, want %q", got, c.want)
		}
	}
}

// The isolation's failed execvp counts only as a line of its own; the shell's message in any case.
func TestReadsAMissingProgramOnlyFromItsOwnLine(t *testing.T) {
	for output, want := range map[string]runtime.FactoryVerificationOutputCheckReason{
		"bwrap: execvp go: No such file or directory":                    runtime.ToolMissing,
		"first\r\nbwrap: execvp go: No such file or directory\r\nlast":   runtime.ToolMissing,
		"first\u2028bwrap: execvp go: No such file or directory\u2029":   runtime.ToolMissing,
		"x bwrap: execvp go: No such file or directory":                  runtime.FactoryVerificationOutputCheckReasonFailed,
		"bwrap: execvp go: No such file or directory.":                   runtime.FactoryVerificationOutputCheckReasonFailed,
		"bwrap: execvp go\nx: No such file or directory":                 runtime.FactoryVerificationOutputCheckReasonFailed,
		"BWRAP: execvp go: no such file or directory":                    runtime.FactoryVerificationOutputCheckReasonFailed,
		"sh: COMMAND NOT FOUND":                                          runtime.ToolMissing,
		"econnrefused":                                                   runtime.FactoryVerificationOutputCheckReasonFailed,
		"XECONNREFUSED":                                                  runtime.FactoryVerificationOutputCheckReasonFailed,
		"(ECONNREFUSED)":                                                 runtime.Network,
		"NO ROUTE TO HOST":                                               runtime.Network,
		"network is unreachable":                                         runtime.Network,
		"Name or service not known":                                      runtime.Network,
		"connection re\u017fused":                                        runtime.FactoryVerificationOutputCheckReasonFailed,
		"name or service not \u212anown":                                 runtime.FactoryVerificationOutputCheckReasonFailed,
		"command not found and Temporary failure in name resolution too": runtime.ToolMissing,
	} {
		if got := ExclusionReason(Ending{Code: code(1), Output: output}); got != want {
			t.Errorf("%q: got %q, want %q", output, got, want)
		}
	}
	if got := ExclusionReason(Ending{TimedOut: true, Code: code(127), Output: "ECONNREFUSED"}); got != runtime.FactoryVerificationOutputCheckReasonTimedOut {
		t.Fatalf("a timeout comes first, got %q", got)
	}
	if got := ExclusionReason(Ending{Code: code(127), Output: "ECONNREFUSED"}); got != runtime.ToolMissing {
		t.Fatalf("a missing program comes before the network, got %q", got)
	}
}

// The preparation cases: a failed tool installation excludes every check as missing its tools, unless it ran out
// of time; a failed or slow after_create is judged like a check.
func TestExcludesEveryCheckWithTheFailedPreparationsReason(t *testing.T) {
	for _, c := range []struct {
		step runtime.HookResult
		want runtime.FactoryVerificationOutputCheckReason
	}{
		{runtime.HookResult{Hook: runtime.HookResultHookInstallTools, Status: runtime.HookResultStatusFailed, Output: "mise ERROR failed to fetch fakenode@24-unreachable"}, runtime.ToolMissing},
		{runtime.HookResult{Hook: runtime.HookResultHookInstallTools, Status: runtime.HookResultStatusFailed, Output: "connect ECONNREFUSED"}, runtime.ToolMissing},
		{runtime.HookResult{Hook: runtime.HookResultHookInstallTools, Status: runtime.HookResultStatusTimedOut}, runtime.FactoryVerificationOutputCheckReasonTimedOut},
		{runtime.HookResult{Hook: runtime.HookResultHookAfterCreate, Status: runtime.HookResultStatusFailed, Output: ""}, runtime.FactoryVerificationOutputCheckReasonFailed},
		{runtime.HookResult{Hook: runtime.HookResultHookAfterCreate, Status: runtime.HookResultStatusTimedOut}, runtime.FactoryVerificationOutputCheckReasonTimedOut},
		{runtime.HookResult{Hook: runtime.HookResultHookAfterCreate, Status: runtime.HookResultStatusFailed, Output: "npm ERR! getaddrinfo ENOTFOUND registry.npmjs.org"}, runtime.Network},
		{runtime.HookResult{Hook: runtime.HookResultHookAfterCreate, Status: runtime.HookResultStatusFailed, Output: "sh: 1: pip: command not found"}, runtime.ToolMissing},
	} {
		if got := PreparationExclusion(c.step); got != c.want {
			t.Errorf("%+v: got %q, want %q", c.step, got, c.want)
		}
	}
}

func TestGivesEachCheckMoreThanAMinuteByDefault(t *testing.T) {
	if CheckTimeout != 15*time.Minute || CheckTimeout <= time.Minute {
		t.Fatalf("check timeout %v", CheckTimeout)
	}
	if OutputBytes != 64*1024 {
		t.Fatalf("output bytes %d", OutputBytes)
	}
}
