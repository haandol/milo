package runner

import (
	"bytes"
	"encoding/json"
	"strconv"
	"strings"
	"unicode/utf8"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/process"
)

// maxSafeInteger is JavaScript's Number.MAX_SAFE_INTEGER: a usage count above it is not known.
const maxSafeInteger = 1<<53 - 1

const changeKind = contract.RuntimeReviewEvidenceSessionProfileStageChange

func pointer[T any](value T) *T { return &value }

// exitCode is a process's exit code as the contract carries it.
func exitCode(code *int) *int64 {
	if code == nil {
		return nil
	}
	return pointer(int64(*code))
}

func codeIs(code *int, value int) bool { return code != nil && *code == value }

// requireCompleted accepts only a process that ended on its own with exit code 0 and bounded output.
func requireCompleted(result process.Result) error {
	switch {
	case !result.Terminated:
		return failure(contract.RuntimeErrorOutcomeUnknown)
	case result.Aborted:
		return failure(contract.RuntimeErrorCancelled)
	case result.TimedOut:
		return failure(contract.RuntimeErrorBudgetExhausted)
	case result.Overflow || !codeIs(result.Code, 0):
		return failure(contract.ToolUnavailable)
	}
	return nil
}

// answerError is the error of an answer that could not be read. A process that failed or was stopped leaves no
// answer or a cut one, so its own end is the error, not the answer.
func answerError(result process.Result, malformed error) error {
	if err := requireCompleted(result); err != nil {
		return err
	}
	return malformed
}

// withDefaults fills the contract's default of a change's execute bit, as parsing a change does.
func withDefaults(changes []contract.Change) []contract.Change {
	out := make([]contract.Change, len(changes))
	for i, change := range changes {
		if change.Executable == nil {
			change.Executable = pointer(false)
		}
		out[i] = change
	}
	return out
}

// runChanges are the run's start point changes as candidate changes, with their defaults.
func runChanges(changes []contract.RuntimeWorkInputRunChange) []contract.Change {
	out := make([]contract.Change, len(changes))
	for i, change := range changes {
		out[i] = contract.Change{Content: change.Content, Encoding: change.Encoding, Executable: change.Executable, Path: change.Path}
	}
	return withDefaults(out)
}

// runChecks are the run's recorded checks as candidate checks.
func runChecks(checks []contract.RuntimeWorkInputRunCheck) []contract.CandidateCheck {
	out := make([]contract.CandidateCheck, len(checks))
	for i, check := range checks {
		out[i] = contract.CandidateCheck(check)
	}
	return out
}

// candidateChecks are the checks the runner ran, as a candidate carries them.
func candidateChecks(checks []domain.CheckResult) []contract.CandidateCheck {
	out := make([]contract.CandidateCheck, len(checks))
	for i, check := range checks {
		out[i] = contract.CandidateCheck(check)
	}
	return out
}

func allPassed(checks []domain.CheckResult) bool {
	for _, check := range checks {
		if check.Status != contract.ProbeReceiptBaseStatusPassed {
			return false
		}
	}
	return true
}

// changeCandidate is a change candidate of exactly these values.
func changeCandidate(changes []contract.Change, checks []contract.CandidateCheck, summary string, scopeChanged bool) contract.Candidate {
	if changes == nil {
		changes = []contract.Change{}
	}
	if checks == nil {
		checks = []contract.CandidateCheck{}
	}
	return contract.Candidate{
		Kind:         changeKind,
		Changes:      changes,
		Checks:       checks,
		Summary:      pointer(summary),
		ScopeChanged: pointer(scopeChanged),
	}
}

// unchangedCandidate is the candidate a plan or an evaluation phase returns: the change it worked from, as the
// control service sent it.
func unchangedCandidate(work *contract.RuntimeWorkInput, summary string) contract.Candidate {
	return changeCandidate(runChanges(work.Run.Changes), runChecks(work.Run.Checks), summary, false)
}

// addUsage adds a later invocation's usage. An app-server session reports totals and turns; a one-shot
// invocation reports neither, and its total is its input plus output.
func addUsage(a, b contract.RuntimeWorkResultUsage) contract.RuntimeWorkResultUsage {
	sum := contract.RuntimeWorkResultUsage{InputTokens: a.InputTokens + b.InputTokens, OutputTokens: a.OutputTokens + b.OutputTokens}
	total := func(u contract.RuntimeWorkResultUsage) int64 {
		if u.TotalTokens != nil {
			return *u.TotalTokens
		}
		return u.InputTokens + u.OutputTokens
	}
	if a.TotalTokens != nil || b.TotalTokens != nil {
		sum.TotalTokens = pointer(total(a) + total(b))
	}
	turns := func(u contract.RuntimeWorkResultUsage) int64 {
		if u.Turns != nil {
			return *u.Turns
		}
		return 0
	}
	if a.Turns != nil || b.Turns != nil {
		sum.Turns = pointer(turns(a) + turns(b))
	}
	// Cached input is a part of the input: an invocation that reported none adds none of it.
	if a.CachedInputTokens != nil || b.CachedInputTokens != nil {
		cached := func(u contract.RuntimeWorkResultUsage) int64 {
			if u.CachedInputTokens != nil {
				return *u.CachedInputTokens
			}
			return 0
		}
		sum.CachedInputTokens = pointer(cached(a) + cached(b))
	}
	return sum
}

// knownUsage reports whether every count is still a safe integer.
func knownUsage(usage contract.RuntimeWorkResultUsage) bool {
	values := []int64{usage.InputTokens, usage.OutputTokens}
	if usage.TotalTokens != nil {
		values = append(values, *usage.TotalTokens)
	}
	if usage.Turns != nil {
		values = append(values, *usage.Turns)
	}
	if usage.CachedInputTokens != nil {
		values = append(values, *usage.CachedInputTokens)
	}
	for _, value := range values {
		if value > maxSafeInteger || value < -maxSafeInteger {
			return false
		}
	}
	return true
}

func cloneUsage(usage *contract.RuntimeWorkResultUsage) *contract.RuntimeWorkResultUsage {
	if usage == nil {
		return nil
	}
	copied := *usage
	if usage.TotalTokens != nil {
		copied.TotalTokens = pointer(*usage.TotalTokens)
	}
	if usage.Turns != nil {
		copied.Turns = pointer(*usage.Turns)
	}
	if usage.CachedInputTokens != nil {
		copied.CachedInputTokens = pointer(*usage.CachedInputTokens)
	}
	return &copied
}

// tailUTF16 is the last n UTF-16 code units of s, as a JavaScript `slice(-n)` keeps them. A surrogate pair the
// cut would split is left out whole, since a Go string cannot hold its lone half.
func tailUTF16(s string, n int) string {
	units := 0
	for i := len(s); i > 0; {
		r, size := utf8.DecodeLastRuneInString(s[:i])
		width := 1
		if r >= 0x10000 {
			width = 2
		}
		if units+width > n {
			return s[i:]
		}
		units += width
		i -= size
	}
	return s
}

// parseJSON reads text as JSON.parse does, keeping numbers exact; ok is false when it is not JSON.
func parseJSON(text string) (any, bool) {
	decoder := json.NewDecoder(strings.NewReader(text))
	decoder.UseNumber()
	var value any
	if err := decoder.Decode(&value); err != nil {
		return nil, false
	}
	if _, err := decoder.Token(); err == nil {
		return nil, false
	}
	return value, true
}

// clone is a deep copy of a contract value through its JSON form.
func clone[T any](value T) (T, error) {
	var out T
	raw, err := json.Marshal(value)
	if err != nil {
		return out, err
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	err = decoder.Decode(&out)
	return out, err
}

func itoa(value int) string { return strconv.Itoa(value) }
