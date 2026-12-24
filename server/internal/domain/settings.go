package domain

import (
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// Bounds is the range and default of a factory setting; an integer setting is valid only inside it.
type Bounds struct {
	Default int64
	Min     int64
	Max     int64
}

// Within reports whether value lies inside the bounds, both ends included.
func (b Bounds) Within(value int64) bool { return value >= b.Min && value <= b.Max }

// StallMS is how long a model process may write nothing before it is stalled and its round stops.
const StallMS = 5 * 60 * 1000

// FactoryMaxActiveMinutes bounds a definition's active time: the service capacity, never an unbounded
// allowance.
const FactoryMaxActiveMinutes = 480

// Bounds and defaults of the Symphony-compatible settings a factory definition may set, in milliseconds where
// the name says so.
var (
	FactoryTurns         = Bounds{Default: 20, Min: 1, Max: 50}
	FactoryStallMS       = Bounds{Default: StallMS, Min: 60_000, Max: 1_800_000}
	FactoryReadTimeoutMS = Bounds{Default: 5_000, Min: 1_000, Max: 60_000}
	FactoryHookTimeoutMS = Bounds{Default: 60_000, Min: 1_000, Max: 600_000}
)

// CheckTimeoutMS bounds a registered check's own time limit, Milo's key `timeoutMs` of a check: 1 second to 60
// minutes, and 15 minutes for a check that declares none, the time the baseline verification gives each check.
// The limit a check runs with is never more than what remains of its round or run.
var CheckTimeoutMS = Bounds{Default: 900_000, Min: 1_000, Max: 3_600_000}

// UITestSeedSeconds bounds the time limit of a UI test's seed command, Milo's key `uiTest.seedSeconds`, in seconds:
// 1 second to 5 minutes, and 1 minute for a UI test that declares none.
var UITestSeedSeconds = Bounds{Default: 60, Min: 1, Max: 300}

// UITestAccountsMax is the most test accounts a UI test declares, and UITestFixtureMax the longest username or
// password of one, in code points. The accounts are local fixture values, never secrets.
const (
	UITestAccountsMax = 5
	UITestFixtureMax  = 200
)

// StallTime reports whether ms is a stall time Milo may pin for a run's executions: 0 turns quiet-time stall
// judgement off, and any other value lies within FactoryStallMS.
func StallTime(ms int64) bool { return ms == 0 || FactoryStallMS.Within(ms) }

// TerminationGraceMS is the grace a stopped execution has to end after it is told to stop.
const TerminationGraceMS = 30_000

// ReplanLimit is how many re-plans a change run may make after its first plan.
const ReplanLimit = 3

// EvaluationDirectory is the directory of an evaluation workspace that holds the probe files; it never
// appears in a candidate change.
const EvaluationDirectory = ".milo-evaluation/"

// FactoryCheckExclusions are why a verified check is left out of the definition Milo registers: its tool
// could not be installed or found, it needs the network or an external service, it failed, or it did not end
// in time.
var FactoryCheckExclusions = [...]runtime.FactoryVerificationOutputCheckReason{
	runtime.ToolMissing, runtime.Network, runtime.FactoryVerificationOutputCheckReasonFailed, runtime.FactoryVerificationOutputCheckReasonTimedOut,
}

// FailureCauses are the causes a review assigns to each finding, in their fixed order. The cause decides what
// may change: unclear requirements change the analysis, decisions or scenarios; missing or wrong business
// knowledge changes the business model or a decision; an ignored instruction, a missing environment or an
// inefficient procedure changes the profile only through a pattern review; an inaccurate evaluation changes an
// evaluation case and makes no change candidate; an incidental or unexplained failure changes nothing.
var FailureCauses = [...]runtime.Cause{
	runtime.RequirementUnclear,
	runtime.KnowledgeGap,
	runtime.InstructionIgnored,
	runtime.EnvironmentGap,
	runtime.EvaluationInaccurate,
	runtime.WorkflowInefficient,
	runtime.Incidental,
}

// RuntimePhases are the steps a running execution reports, in order: planning, modifying code, running the
// registered checks, and evaluating independently.
var RuntimePhases = [...]runtime.RuntimeObservationPhase{
	runtime.RuntimeObservationPhasePlanning, runtime.RuntimeObservationPhaseModifying, runtime.Checking, runtime.RuntimeObservationPhaseEvaluating,
}

// FactoryPath is where a project defines its Milo factory: its prompt template, checks and required CI.
const FactoryPath = "MILO.md"

// DefaultLimits are the product's limits, which a limit written empty returns to. Their token limit is
// DefaultTokenLimit, which a limits record without one also has.
var DefaultLimits = cstore.Limits{ActiveMS: 240 * 60 * 1000, Rounds: 20}

// DefaultTokenLimit is the total tokens an allowance without a token limit of its own may record.
const DefaultTokenLimit = 40_000_000

// MaxTokenLimit bounds a limit's tokens: the service capacity, never an unbounded allowance.
const MaxTokenLimit = 200_000_000

// RetryBaseMS is the wait before the first retry after an infrastructure failure.
const RetryBaseMS = 10_000

// FactoryRetryBackoffMS bounds the longest wait between retries a factory definition may set, with its default.
var FactoryRetryBackoffMS = struct{ Default, Min, Max float64 }{Default: 300_000, Min: 10_000, Max: 3_600_000}
