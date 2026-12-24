package domain

import (
	"bytes"
	"encoding/json"
	"slices"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// DevelopmentCheck is a check a profile registers: its name and the command that runs it.
type DevelopmentCheck = runtime.Check

// CheckResult is the observed result of running one registered check.
type CheckResult = runtime.RuntimeWorkflowObservationCheck

// CheckIdentity is what identifies a registered check and the results of running it: its name and its
// command. Two checks have the same identity exactly when their names and commands are equal.
func CheckIdentity(name string, command []string) string {
	if command == nil {
		command = []string{}
	}
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	// A string and a list of strings always encode.
	_ = encoder.Encode([]any{name, command})
	return string(bytes.TrimSuffix(buffer.Bytes(), []byte("\n")))
}

// DevelopmentChecksPassed reports whether every registered occurrence has a successful result: one passed
// result with exit code 0 per registered check, matched by identity, so duplicate names cannot hide a failed
// run. No registered check never passes.
func DevelopmentChecksPassed(registered []DevelopmentCheck, results []CheckResult) bool {
	if len(registered) == 0 || len(results) != len(registered) {
		return false
	}
	for _, result := range results {
		if result.Status != runtime.ProbeReceiptBaseStatusPassed || result.ExitCode == nil || *result.ExitCode != 0 {
			return false
		}
	}
	expected := make([]string, len(registered))
	for i, check := range registered {
		expected[i] = CheckIdentity(check.Name, check.Command)
	}
	actual := make([]string, len(results))
	for i, result := range results {
		actual[i] = CheckIdentity(result.Name, result.Command)
	}
	slices.Sort(expected)
	slices.Sort(actual)
	return slices.Equal(expected, actual)
}

// RecordedChecksPassed is DevelopmentChecksPassed over a run's registered checks and the results it recorded,
// as the canonical store keeps them. A recorded exit code that is not a whole number never passes.
func RecordedChecksPassed(registered []cstore.DevelopmentCheck, results []cstore.CheckResult) bool {
	checks := make([]DevelopmentCheck, len(registered))
	for i, check := range registered {
		checks[i] = DevelopmentCheck{Name: check.Name, Command: check.Command}
	}
	observed := make([]CheckResult, len(results))
	for i, result := range results {
		var exit *int64
		if result.ExitCode != nil {
			code := int64(*result.ExitCode)
			if float64(code) != *result.ExitCode {
				code = -1
			}
			exit = &code
		}
		observed[i] = CheckResult{Name: result.Name, Command: result.Command, ExitCode: exit,
			Status: runtime.ProbeReceiptBaseStatus(result.Status)}
	}
	return DevelopmentChecksPassed(checks, observed)
}

// ChangeChecksHeld reports whether a change's results hold the checks its kind of delivery needs before it is
// evaluated and published: every registered check passing, or, for a bootstrap change whose profile registers
// no check, no result reported at all.
func ChangeChecksHeld(registered []DevelopmentCheck, results []CheckResult) bool {
	if len(registered) > 0 {
		return DevelopmentChecksPassed(registered, results)
	}
	return len(results) == 0
}

// InFlightStatuses are the statuses of work in flight: queued, running or awaiting an external result.
var InFlightStatuses = []cstore.RunStatus{cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingExternal}

// EndedStatuses are the statuses a run ends in — completed, failed or cancelled; a write that records one of
// them on a run without it ends that run, and its end counts once, by that write.
var EndedStatuses = []cstore.RunStatus{cstore.RunStatusCompleted, cstore.RunStatusFailed, cstore.RunStatusCancelled}

// RunEnded reports whether a run of the status has ended (see EndedStatuses).
func RunEnded(status cstore.RunStatus) bool { return slices.Contains(EndedStatuses, status) }

// SettleableWrites are the admitted writes that carry a commit and hold the writes of their logical change
// while their outcome is unclear; an administrator may settle them once reads cannot.
var SettleableWrites = []cstore.OperationKind{cstore.Publish, cstore.Integrate, cstore.CiRepair}

// BootstrapChange reports whether a run is a change of a project whose frozen profile registers no
// development check. Such a change is planned, built and evaluated as usual, but its scenarios are judged by
// execution evidence alone and its result is published only as a draft that people review and merge. It never
// earns ordinary delivery, a review tier or a Milo merge. Checks it brings in count only once a baseline and
// profile activation register them, so until then the next change is one too.
func BootstrapChange(kind cstore.RunKind, checks []cstore.DevelopmentCheck) bool {
	return kind == cstore.RunKindChange && len(checks) == 0
}

// ExternalChecksPassed reports whether every required external check passed for exactly the pull request's
// head and target: a passed, trusted and enforced result attesting the same head and base commits. An empty
// requirement list never passes.
func ExternalChecksPassed(required []string, pull *cstore.RemotePull) bool {
	if len(required) == 0 {
		return false
	}
	for _, name := range required {
		found := false
		for _, check := range pull.Checks {
			if check.Name == name && check.Status == cstore.CiCheckStatusPassed && check.Trusted && check.Enforced &&
				check.HeadSHA == pull.HeadSHA && check.BaseSHA != nil && *check.BaseSHA == pull.BaseSHA {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

// RepeatedFailureRounds is how many consecutive rounds with the same failure stop a run from building again.
const RepeatedFailureRounds = 3

// NormalizeName is a ticket state or label name as Milo compares it: trimmed and lowercase, as
// `value.trim().toLowerCase()` reads it.
func NormalizeName(value string) string { return js.ToLowerCase(jsjson.Trim(value)) }

// tierRanks order the review tiers by the human approvals they need: low 0, medium 1 and high 2.
var tierRanks = map[cstore.PullTierLabel]int{cstore.PullTierLabelLow: 0, cstore.PullTierLabelMedium: 1, cstore.PullTierLabelHigh: 2}

// TierRank is a review tier's place in the order of the human review it needs, which is also the number of
// approvals it requires: low 0, medium 1 and high 2.
func TierRank(tier cstore.PullTierLabel) int { return tierRanks[tier] }

// TierAbove reports whether tier a needs more review than tier b.
func TierAbove(a, b cstore.PullTierLabel) bool { return tierRanks[a] > tierRanks[b] }

// ScenarioVerificationLabels name each pre-merge check method of a scenario as people read it.
var ScenarioVerificationLabels = map[cstore.ScenarioVerificationKind]string{
	cstore.RegisteredCheck: "등록 검사",
	cstore.NewTest:         "새 테스트",
	cstore.RequiredCi:      "필수 외부 CI",
	cstore.NotCheckable:    "병합 전 검사 불가",
}
