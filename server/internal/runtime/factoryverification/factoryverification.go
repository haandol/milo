// Package factoryverification judges why a factory definition's check, or the preparation before the checks,
// is excluded from a baseline's verified checks: it ran out of time, a program it named was missing, the
// isolation refused a connection it needed, or it simply failed.
//
// The judgement reads only how the process ended and a bounded tail of its output; nothing of that output
// leaves the runner.
package factoryverification

import (
	"regexp"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// CheckTimeout is the time limit of a verification check that declares none (domain.CheckTimeoutMS), always
// within what remains of the baseline run; a check that declares its own limit runs within that one. Typical
// test suites end well inside it; a check that hangs, for instance waiting on a service the isolation never lets
// it reach, is excluded as timed out instead of using up the run, so the other checks and the import still run.
// Registered checks in a round get the same default.
var CheckTimeout = time.Duration(domain.CheckTimeoutMS.Default) * time.Millisecond

// OutputBytes is how much of the end of each output stream the classification reads.
const OutputBytes = 64 * 1024

// Reason is why a check that did not pass is excluded.
type Reason = runtime.FactoryVerificationOutputCheckReason

// Ending is how a process that did not pass ended: its exit code (nil when a signal ended it), whether it
// reached its time limit, and the output the classification reads.
type Ending struct {
	Code     *int
	TimedOut bool
	Output   string
}

// lineTerminator is what a JavaScript multiline ^ and $ match beside.
const lineTerminator = `[\n\r\x{2028}\x{2029}]`

// toolMissing is a program the check or hook named that was not there: the shell's "command not found" (exit
// 127) or the isolation's failed execvp of an argv check whose program does not exist, on a line of its own.
var toolMissing = []*regexp.Regexp{
	caseless("command not found"),
	regexp.MustCompile(`(?:\A|` + lineTerminator + `)bwrap: execvp [^\n]*: No such file or directory(?:` +
		lineTerminator + `|\z)`),
}

// network is a connection the isolation refused. A check runs in a network namespace of its own whose only
// interface is its loopback, so a database server, a registry or any other service is unreachable: name
// resolution fails (ENOTFOUND, EAI_AGAIN, "Temporary failure in name resolution", "Name or service not known",
// "Could not resolve host") and a connect fails, to the loopback too unless the check itself listens there
// (ECONNREFUSED, ENETUNREACH, EHOSTUNREACH, "Connection refused", "Network is unreachable", "No route to host"). These are the messages of the C library
// and of Node, Python, curl and the common database clients; a failure that prints none of them is a plain
// failure.
var network = []*regexp.Regexp{
	regexp.MustCompile(`\b(?:ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ENETUNREACH|EHOSTUNREACH)\b`),
	caseless("temporary failure in name resolution"),
	caseless("name or service not known"),
	caseless("could not resolve host"),
	caseless("connection refused"),
	caseless("network is unreachable"),
	caseless("no route to host"),
}

// caseless matches phrase with ASCII letters in either case and nothing else folded, as a JavaScript /i
// pattern without the u flag matches an ASCII phrase: unlike Go's (?i), it never takes the Kelvin sign for a
// k or the long s for an s.
func caseless(phrase string) *regexp.Regexp {
	var b strings.Builder
	for _, r := range phrase {
		if lower := r | 0x20; lower >= 'a' && lower <= 'z' {
			b.WriteString("[" + string(lower) + string(lower-0x20) + "]")
			continue
		}
		b.WriteString(regexp.QuoteMeta(string(r)))
	}
	return regexp.MustCompile(b.String())
}

// ExclusionReason is why a process that did not pass is excluded, from how it ended and the bounded tail of
// its output: a timeout, then a missing program, then a refused connection; anything else failed.
func ExclusionReason(ending Ending) Reason {
	if ending.TimedOut {
		return runtime.FactoryVerificationOutputCheckReasonTimedOut
	}
	if (ending.Code != nil && *ending.Code == 127) || matches(toolMissing, ending.Output) {
		return runtime.ToolMissing
	}
	if matches(network, ending.Output) {
		return runtime.Network
	}
	return runtime.FactoryVerificationOutputCheckReasonFailed
}

func matches(patterns []*regexp.Regexp, output string) bool {
	for _, pattern := range patterns {
		if pattern.MatchString(output) {
			return true
		}
	}
	return false
}

// CheckExclusion is the reason of a check that ran and did not pass, read from the last OutputBytes of its
// standard output and of its standard error.
func CheckExclusion(result process.Result) Reason {
	return ExclusionReason(Ending{
		Code:     result.Code,
		TimedOut: result.TimedOut,
		Output:   tail(result.Stdout) + "\n" + tail(result.Stderr),
	})
}

// PreparationExclusion is the reason every check gets when a preparation step failed before them. The tool
// installation failing means the declared tools are missing, unless it ran out of time; the hook is judged
// like a check, from its kept output.
func PreparationExclusion(step runtime.HookResult) Reason {
	if step.Status == runtime.HookResultStatusTimedOut {
		return runtime.FactoryVerificationOutputCheckReasonTimedOut
	}
	if step.Hook == runtime.HookResultHookInstallTools {
		return runtime.ToolMissing
	}
	return ExclusionReason(Ending{Output: step.Output})
}

// tail is the last OutputBytes of a stream's UTF-8 bytes, decoded again as a JavaScript runtime decodes them:
// each continuation byte the cut left without its lead becomes one U+FFFD.
func tail(output string) string {
	if len(output) <= OutputBytes {
		return output
	}
	rest := output[len(output)-OutputBytes:]
	var b strings.Builder
	for rest != "" && !utf8.RuneStart(rest[0]) {
		b.WriteRune(utf8.RuneError)
		rest = rest[1:]
	}
	b.WriteString(rest)
	return b.String()
}
