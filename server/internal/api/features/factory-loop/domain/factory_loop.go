package factoryloopdomain

import (
	"encoding/json"
	"slices"
	"strconv"
	"strings"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/improvement"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// FactoryLoopPath is where a project keeps its factory loop definition: the same format and adoption rules as
// `MILO.md`, for the loop that improves the factory itself.
const FactoryLoopPath = ".milo/factory/MILO.md"

// FactoryLoopRun reports whether a run belongs to the factory loop: a pattern review (a review of no request)
// or an improvement request.
func FactoryLoopRun(run *cstore.RunsClass) bool {
	return IsImprovementRun(run) || (run.Kind == cstore.RunKindReview && (run.RequestID == nil || *run.RequestID == ""))
}

// DefaultFactoryLoopInstructions are the factory loop's work instructions when no active factory loop
// definition gives its own body. They are a strict template over the improvement request, as a definition's
// body is.
const DefaultFactoryLoopInstructions = "Improve this project's software factory for the improvement request below.\n" +
	"Change only the factory definition (`MILO.md`), the harness instructions (`AGENTS.md` and the development guide)\n" +
	"and the mechanical checks its registered checks run. Never change product code, tests, check configuration, CI\n" +
	"definitions or `.milo/factory/MILO.md`. When agents ignored a rule a check can verify, add or extend that check\n" +
	"rather than only adding guidance. Keep every change small and tied to its improvement point.\n" +
	"\n" +
	"{{ issue.title }}\n" +
	"\n" +
	"{{ issue.description }}"

func itoa(value int64) string { return strconv.FormatInt(value, 10) }

// DefaultFactoryLoopDefinition is the factory loop definition Milo writes into a repository that has none,
// filled with every key the factory loop takes at its default, as Symphony's `WORKFLOW.md` is. A project
// without an active definition runs on exactly these settings, so committing this file unchanged changes
// nothing.
var DefaultFactoryLoopDefinition = strings.Join([]string{
	"---",
	"# 팩토리 마일로 루프 정의: 반복된 리뷰 지적으로 이 프로젝트의 팩토리(MILO.md·하네스 지침·검사)를 고칩니다.",
	"# 모든 키가 기본값으로 채워져 있습니다. 바꾼 내용은 관리자가 활성화해야 적용됩니다.",
	`# 패턴 리뷰 주기. 꺼짐이 기본이고, 예: { unit: week, weekday: 1, time: "09:00", timezone: Asia/Seoul }`,
	"schedule: null",
	"# 패턴 리뷰와 개선 요청 하나의 한도",
	"limits:",
	"  rounds: " + itoa(int64(domain.DefaultLimits.Rounds)),
	"  activeMinutes: " + itoa(int64(domain.DefaultLimits.ActiveMS/60_000)),
	"  tokens: " + itoa(domain.DefaultTokenLimit),
	"# 개선 빌드가 프로덕트 마일로 루프의 등록 검사에 더해 실행할 검사",
	"checks: []",
	"# 기본 긴장 지표: 작업 완료율(끝난 요청 가운데 병합된 비율) ↔ 비용(완료한 요청당 토큰·활성 시간)",
	"metrics:",
	"  goal: " + string(DefaultMetrics.Goal),
	"  tension: " + string(DefaultMetrics.Tension),
	"  window_days: " + itoa(int64(DefaultMetrics.WindowDays)),
	"agent:",
	"  max_turns: " + itoa(domain.FactoryTurns.Default),
	"  max_retry_backoff_ms: " + itoa(int64(domain.FactoryRetryBackoffMS.Default)),
	"codex:",
	"  stall_timeout_ms: " + itoa(domain.FactoryStallMS.Default),
	"  turn_timeout_ms: " + itoa(factoryTurnTimeoutMS),
	"  read_timeout_ms: " + itoa(domain.FactoryReadTimeoutMS.Default),
	"hooks:",
	"  timeout_ms: " + itoa(domain.FactoryHookTimeoutMS.Default),
	"---",
	DefaultFactoryLoopInstructions,
	"",
}, "\n")

// defaultDefinition is the definition the parser reads from DefaultFactoryLoopDefinition with the factory goal.
func defaultDefinition() runtime.FactoryDefinition {
	of := schemaset.Of[int64]
	return runtime.FactoryDefinition{
		Checks: schemaset.Null[[]runtime.Check](),
		Limits: schemaset.Of(runtime.FactoryDefinitionLimits{
			Rounds:        of(int64(domain.DefaultLimits.Rounds)),
			ActiveMinutes: of(int64(domain.DefaultLimits.ActiveMS / 60_000)),
			Tokens:        of(domain.DefaultTokenLimit),
		}),
		Agent: schemaset.Of(runtime.FactoryDefinitionAgent{
			MaxTurns:          of(domain.FactoryTurns.Default),
			MaxRetryBackoffMS: of(int64(domain.FactoryRetryBackoffMS.Default)),
		}),
		Codex: schemaset.Of(runtime.FactoryDefinitionCodex{
			StallTimeoutMS: of(domain.FactoryStallMS.Default),
			TurnTimeoutMS:  of(factoryTurnTimeoutMS),
			ReadTimeoutMS:  of(domain.FactoryReadTimeoutMS.Default),
		}),
		Hooks:    schemaset.Of(runtime.FactoryDefinitionHooks{TimeoutMS: of(domain.FactoryHookTimeoutMS.Default)}),
		Schedule: schemaset.Null[runtime.PatternSchedule](),
		Metrics: schemaset.Of(runtime.FactoryDefinitionMetrics{
			Goal:       schemaset.Of(runtime.FactoryDefinitionMetricsGoal(DefaultMetrics.Goal)),
			Tension:    schemaset.Of(runtime.FactoryDefinitionMetricsTension(DefaultMetrics.Tension)),
			WindowDays: of(int64(DefaultMetrics.WindowDays)),
		}),
	}
}

// FactoryLoopSettings are the factory goal's adopted settings: when the pattern review runs, the allowance of
// the pattern review and of each improvement request, the checks every improvement build runs besides the
// product's registered checks, the turn and retry limits, workspace hooks and language tools, the tension pair
// (none means DefaultMetrics) and the work prompt template. The store keeps them as part of a
// FactoryLoopDefinition; no contract type holds them alone.
type FactoryLoopSettings struct {
	Schedule     *cstore.FactoryLoopDefinitionSchedule `json:"schedule"`
	Limits       cstore.Limits                         `json:"limits"`
	Checks       []cstore.DevelopmentCheck             `json:"checks"`
	Agent        *cstore.FactoryLoopDefinitionAgent    `json:"agent,omitzero"`
	Hooks        *cstore.FactoryLoopDefinitionHooks    `json:"hooks,omitzero"`
	Tools        cstore.Record[string]                 `json:"tools,omitzero"`
	Metrics      *cstore.FactoryLoopDefinitionMetrics  `json:"metrics,omitzero"`
	Instructions string                                `json:"instructions"`
}

// FactoryLoopContent is the factory loop definition a definition file yields, before the store gives it its
// identity, revision and times.
type FactoryLoopContent struct {
	Name string `json:"name"`
	FactoryLoopSettings
	Source   cstore.FactorySource `json:"source"`
	ParentID *string              `json:"parentId"`
}

// defaultSettings are the settings the default definition yields over nothing: the factory loop's settings
// without an active definition.
func defaultSettings() FactoryLoopSettings {
	content := FactoryLoopCandidate(nil, defaultDefinition(), DefaultFactoryLoopInstructions,
		cstore.FactorySource{Path: FactoryLoopPath, Commit: strings.Repeat("0", 40)},
		&FactoryLoopSettings{Limits: domain.DefaultLimits, Checks: []cstore.DevelopmentCheck{}})
	return content.FactoryLoopSettings
}

// FactoryLoopSettingsOf are the factory loop settings in effect: the active definition's, or the default
// definition's without one (nil).
func FactoryLoopSettingsOf(definition *cstore.FactoryLoopDefinition) FactoryLoopSettings {
	if definition == nil {
		return defaultSettings()
	}
	return FactoryLoopSettings{
		Schedule: definition.Schedule, Limits: definition.Limits, Checks: definition.Checks,
		Agent: definition.Agent, Hooks: definition.Hooks, Tools: definition.Tools, Metrics: definition.Metrics,
		Instructions: definition.Instructions,
	}
}

// LoopMetrics is the tension pair a loop's settings observe: theirs, or DefaultMetrics when they name none.
func LoopMetrics(metrics *cstore.FactoryLoopDefinitionMetrics) cstore.FactoryLoopDefinitionMetrics {
	if metrics == nil {
		return DefaultMetrics
	}
	return *metrics
}

// ActiveSchedule is the schedule the pattern review runs by: the active definition's, from its activation (or
// the definition's creation when the project records no activation), or none.
func ActiveSchedule(project *cstore.Project, definition *cstore.FactoryLoopDefinition) *improvement.Schedule {
	if definition == nil || definition.Schedule == nil {
		return nil
	}
	setAt := definition.CreatedAt
	if at, ok := project.FactoryLoopActivatedAt.Get(); ok {
		setAt = at
	}
	return &improvement.Schedule{PatternSchedule: runtimeSchedule(*definition.Schedule), SetAt: int64(setAt)}
}

func runtimeSchedule(schedule cstore.FactoryLoopDefinitionSchedule) runtime.PatternSchedule {
	day := func(value *float64) *int64 {
		if value == nil {
			return nil
		}
		number := int64(*value)
		return &number
	}
	return runtime.PatternSchedule{
		Unit: runtime.PatternScheduleUnit(schedule.Unit), Time: schedule.Time, Timezone: schedule.Timezone,
		Weekday: day(schedule.Weekday), MonthDay: day(schedule.MonthDay),
	}
}

func storeSchedule(schedule runtime.PatternSchedule) *cstore.FactoryLoopDefinitionSchedule {
	day := func(value *int64) *float64 {
		if value == nil {
			return nil
		}
		number := float64(*value)
		return &number
	}
	return &cstore.FactoryLoopDefinitionSchedule{
		Unit: cstore.FactoryLoopDefinitionScheduleUnit(schedule.Unit), Time: schedule.Time, Timezone: schedule.Timezone,
		Weekday: day(schedule.Weekday), MonthDay: day(schedule.MonthDay),
	}
}

// FactoryLoopProfile is the profile a run of the factory loop works under: the product's active profile, whose
// registered checks every improvement build still runs and whose definition the benchmark compares, with the
// factory loop's allowance, added checks (those whose names the product's checks lack, required wherever the
// product workflow's change work requires its own), turn and retry limits, workspace hooks over the
// product's, language tools (the product's when the loop names none) and work template.
func FactoryLoopProfile(product cstore.Profile, settings FactoryLoopSettings) cstore.Profile {
	var added []cstore.DevelopmentCheck
	for _, check := range settings.Checks {
		if !slices.ContainsFunc(product.Checks, func(own cstore.DevelopmentCheck) bool { return own.Name == check.Name }) {
			added = append(added, check)
		}
	}
	profile := product
	if product.Workflow != nil {
		workflow := *product.Workflow
		workflow.Steps = make([]cstore.ProfileWorkflowStep, len(product.Workflow.Steps))
		for i, step := range product.Workflow.Steps {
			if step.Stage == cstore.TaskKindChange && slices.Contains(step.Outputs, "change_candidate") {
				required := slices.Clone(step.RequiredChecks)
				for _, check := range added {
					required = append(required, cstore.ProfileWorkflowStepRequiredCheck{
						Name: check.Name, Command: slices.Clone(check.Command),
					})
				}
				step.RequiredChecks = required
			}
			workflow.Steps[i] = step
		}
		profile.Workflow = &workflow
	}
	profile.Limits = settings.Limits
	profile.Checks = append(slices.Clone(product.Checks), added...)
	profile.HarnessInstructions = settings.Instructions
	if profile.HarnessInstructions == "" {
		profile.HarnessInstructions = DefaultFactoryLoopInstructions
	}
	template := true
	profile.InstructionsTemplate = &template
	var factory cstore.ProfileFactory
	if product.Factory != nil {
		factory = *product.Factory
	}
	factory.Agent = nil
	if agent := settings.Agent; agent != nil {
		factory.Agent = &cstore.ProfileFactoryAgent{MaxTurns: agent.MaxTurns, RetryBackoffMaxMS: agent.RetryBackoffMaxMS}
	}
	if settings.Hooks != nil || factory.Hooks != nil {
		var hooks cstore.ProfileFactoryHooks
		if factory.Hooks != nil {
			hooks = *factory.Hooks
		}
		if own := settings.Hooks; own != nil {
			hooks.AfterCreate = or(own.AfterCreate, hooks.AfterCreate)
			hooks.BeforeRun = or(own.BeforeRun, hooks.BeforeRun)
			hooks.AfterRun = or(own.AfterRun, hooks.AfterRun)
			hooks.BeforeRemove = or(own.BeforeRemove, hooks.BeforeRemove)
			hooks.TimeoutMS = or(own.TimeoutMS, hooks.TimeoutMS)
		}
		factory.Hooks = &hooks
	}
	if settings.Tools != nil {
		factory.Tools = settings.Tools
	}
	profile.Factory = &factory
	return profile
}

// or is value when it is set, otherwise fallback.
func or[T any](value, fallback *T) *T {
	if value != nil {
		return value
	}
	return fallback
}

// FactoryLoopCandidate is the factory loop definition a definition file yields over the active one (nil
// without one): as for `MILO.md`, a key it leaves out keeps the active value and a key written empty clears it
// (no schedule, the default limits, no added checks or setting). A file without a body keeps the active
// instructions. A definition without a name is named after the path and the short commit. inherited are the
// settings it inherits from; nil means those of active.
func FactoryLoopCandidate(active *cstore.FactoryLoopDefinition, definition runtime.FactoryDefinition, body string,
	source cstore.FactorySource, inherited *FactoryLoopSettings) FactoryLoopContent {
	if inherited == nil {
		settings := FactoryLoopSettingsOf(active)
		inherited = &settings
	}
	parts := definitionParts(definition, loopParts{
		Agent: inherited.Agent, Hooks: inherited.Hooks, Tools: inherited.Tools, Metrics: inherited.Metrics,
	})
	name, named := definition.Name.Get()
	if !named {
		name = FactoryLoopPath + " " + js.PrefixUTF16(source.Commit, 7)
	}
	schedule := inherited.Schedule
	if definition.Schedule.Present {
		schedule = nil
		if value, set := definition.Schedule.Get(); set {
			schedule = storeSchedule(value)
		}
	}
	checks := inherited.Checks
	if definition.Checks.Present {
		checks = []cstore.DevelopmentCheck{}
		for _, check := range definition.Checks.Value {
			checks = append(checks, domain.StoredCheck(check))
		}
	}
	instructions := body
	if instructions == "" {
		instructions = inherited.Instructions
	}
	var parentID *string
	if active != nil {
		id := active.ID
		parentID = &id
	}
	return FactoryLoopContent{
		Name: name,
		FactoryLoopSettings: FactoryLoopSettings{
			Schedule:     schedule,
			Limits:       profiledomain.CandidateLimits(inherited.Limits, definitionLimits(definition.Limits)),
			Checks:       checks,
			Agent:        parts.Agent,
			Hooks:        parts.Hooks,
			Tools:        parts.Tools,
			Metrics:      parts.Metrics,
			Instructions: instructions,
		},
		Source:   source,
		ParentID: parentID,
	}
}

// definitionLimits are a definition's limits as the profile candidate reads them.
func definitionLimits(limits schemaset.Nullable[runtime.FactoryDefinitionLimits]) schemaset.Nullable[profiledomain.DefinitionLimits] {
	number := func(value schemaset.Nullable[int64]) schemaset.Nullable[float64] {
		return schemaset.Nullable[float64]{Present: value.Present, Null: value.Null, Value: float64(value.Value)}
	}
	return schemaset.Nullable[profiledomain.DefinitionLimits]{
		Present: limits.Present,
		Null:    limits.Null,
		Value: profiledomain.DefinitionLimits{
			Rounds: number(limits.Value.Rounds), ActiveMinutes: number(limits.Value.ActiveMinutes), Tokens: number(limits.Value.Tokens),
		},
	}
}

// SameSettings reports whether two factory loop settings hold the same adopted settings, whatever the key
// order of their values; absent metrics are the defaults.
func SameSettings(a, b FactoryLoopSettings) bool { return adopted(a) == adopted(b) }

func adopted(value FactoryLoopSettings) string {
	var tools any
	if value.Tools != nil {
		tools = value.Tools
	}
	var hooks, agent any
	if value.Hooks != nil {
		hooks = value.Hooks
	}
	if value.Agent != nil {
		agent = value.Agent
	}
	checks := value.Checks
	if checks == nil {
		checks = []cstore.DevelopmentCheck{}
	}
	raw, err := json.Marshal([]any{
		value.Schedule, value.Limits, checks, agent, hooks, tools, LoopMetrics(value.Metrics), value.Instructions,
	})
	if err != nil {
		panic(err)
	}
	tree, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return profiledomain.Canonical(tree)
}
