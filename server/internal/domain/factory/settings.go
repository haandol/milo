package factory

import (
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// FactoryLoopPath is the project's factory loop definition: the same format and adoption rules as MILO.md
// (domain.FactoryPath), for the loop that improves the factory itself.
const FactoryLoopPath = ".milo/factory/MILO.md"

// The two goals a definition is read for: product (MILO.md, tickets become code changes) and factory
// (.milo/factory/MILO.md, recurring review findings become factory changes).
const (
	Product = cstore.Product
	Factory = cstore.Factory
)

// Bounds of a definition's settings that domain does not hold yet; the settings domain holds are used from
// there (domain.FactoryTurns, FactoryStallMS, FactoryReadTimeoutMS, FactoryHookTimeoutMS,
// FactoryMaxActiveMinutes).
var (
	FactoryPollMS           = domain.Bounds{Default: 60_000, Min: 60_000, Max: 600_000}
	FactoryRetryBackoffMS   = domain.Bounds{Default: 300_000, Min: 10_000, Max: 3_600_000}
	FactoryTurnTimeoutMS    = domain.Bounds{Default: 3_600_000, Min: 60_000, Max: 3_600_000}
	FactoryMetricWindowDays = domain.Bounds{Default: 7, Min: 1, Max: 90}
	concurrencyBounds       = domain.Bounds{Min: 1, Max: MaxConcurrency}
)

const (
	// MaxConcurrency is the most work the service runs at once for a project, and the cap of every
	// concurrency setting.
	MaxConcurrency = 50
	// FactoryMaxRounds bounds a definition's rounds: the service capacity, never an unbounded allowance.
	FactoryMaxRounds = 100
	// FactoryToolsMax is the most language tools a definition declares.
	FactoryToolsMax = 10
	// ProblemsMax is the number of problems a refused definition reports at most.
	ProblemsMax = 20
	// BodyMax is the longest body a definition may have, in UTF-16 code units.
	BodyMax = 100_000

	hookMax        = 20_000
	listMax        = 50
	reportedMax    = 50
	reportedKeyMax = 200
	byState        = "max_concurrent_agents_by_state"
)

// The goal and tension a loop's metrics name, and both loops' default pair.
var (
	MetricGoals    = []cstore.GoalEnum{cstore.CompletionRate, cstore.CiFirstPass}
	MetricTensions = []cstore.Tension{cstore.Cost, cstore.Rounds}
	DefaultMetrics = cstore.ProfileFactoryMetrics{
		Goal: cstore.CompletionRate, Tension: cstore.Cost, WindowDays: float64(FactoryMetricWindowDays.Default),
	}
)

// IgnoredKeys are the Symphony keys Milo deliberately does not take: tracker selection and credentials live in
// the project's connections, the workspace in the task session, and the Codex command and approval and sandbox
// policy are pinned. They are removed before validation and reported, never applied.
var IgnoredKeys = []string{
	"tracker.kind",
	"tracker.provider",
	"tracker.endpoint",
	"tracker.api_key",
	"tracker.project_slug",
	"workspace",
	"codex.command",
	"codex.approval_policy",
	"codex.thread_sandbox",
	"codex.turn_sandbox_policy",
	"server",
	"worker",
}

// goalIgnoredKeys are the keys only the other goal takes, reported and ignored like the Symphony keys.
var goalIgnoredKeys = map[cstore.FactoryGoal][]string{
	cstore.Product: {"schedule"},
	cstore.Factory: {
		"requiredCi",
		"tracker",
		"landing",
		"preview",
		"uiTest",
		"polling",
		"agent.max_concurrent_agents",
		"agent." + byState,
	},
}

// symphonyRanges are Symphony's positive integer settings and the range Milo takes for each, in the order
// readable definitions move them.
var symphonyRanges = []struct {
	key    string
	bounds domain.Bounds
}{
	{"polling.interval_ms", FactoryPollMS},
	{"agent.max_concurrent_agents", concurrencyBounds},
	{"agent.max_turns", domain.FactoryTurns},
	{"agent.max_retry_backoff_ms", FactoryRetryBackoffMS},
	{"codex.stall_timeout_ms", domain.FactoryStallMS},
	{"codex.turn_timeout_ms", FactoryTurnTimeoutMS},
	{"codex.read_timeout_ms", domain.FactoryReadTimeoutMS},
	{"hooks.timeout_ms", domain.FactoryHookTimeoutMS},
}
