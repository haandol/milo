package factory

import (
	"encoding/json"
	"math"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// over is a definition value over an inherited one: absent inherits, null clears (nil), anything else
// replaces.
func over[T any, U any](value schemaset.Nullable[T], inherited *U, convert func(T) U) *U {
	if !value.Present {
		return inherited
	}
	if value.Null {
		return nil
	}
	v := convert(value.Value)
	return &v
}

func same[T any](v T) T { return v }

// recast is a contract value as the contract type of the same shape in another set.
func recast[T any](v any) T {
	data, err := json.Marshal(v)
	if err != nil {
		panic(err)
	}
	var value T
	if err := json.Unmarshal(data, &value); err != nil {
		panic(err)
	}
	return value
}
func number(v int64) float64 { return float64(v) }

// list is over for a list setting, which the contract holds as a slice that is nil when absent.
func list(value schemaset.Nullable[[]string], inherited []string) []string {
	if !value.Present {
		return inherited
	}
	if value.Null {
		return nil
	}
	return value.Value
}

// FactoryDefinitionParts splits a validated definition into the operational part, applied without an
// administrator's adoption, and the settings that need adoption: the definition's settings over inherited,
// the active profile's. A key the definition leaves out keeps the inherited value at every level, a key written
// empty clears it, and a section left with no value goes. The per-state concurrency is keyed by normalized
// ticket state, the lower of two limits whose states normalize alike.
func FactoryDefinitionParts(definition runtime.FactoryDefinition, inherited cstore.ProfileFactory) (cstore.FactoryOperations, cstore.ProfileFactory) {
	agent, _ := definition.Agent.Get()
	codex, _ := definition.Codex.Get()
	polling, _ := definition.Polling.Get()
	limits := jsjson.NewObject()
	if states, ok := agent.MaxConcurrentAgentsByState.Get(); ok {
		for _, entry := range states {
			state := domain.NormalizeName(entry.Key)
			limit := float64(entry.Value)
			switch earlier, ok := limits.Number(state); {
			case ok:
				limit = math.Min(earlier, limit)
			case state == "__proto__":
				// Assigning a number to an object's prototype changes nothing.
				continue
			case objectPrototype[state]:
				// The TypeScript reads the inherited member (a function) as the earlier limit: NaN.
				limit = math.NaN()
			}
			limits.Set(state, limit)
		}
	}
	byState := cstore.Record[float64]{}
	for _, key := range limits.Keys() {
		limit, _ := limits.Number(key)
		byState = append(byState, cstore.Entry[float64]{Key: key, Value: limit})
	}
	operations := cstore.FactoryOperations{
		PollIntervalMS:       numberOf(polling.IntervalMS),
		MaxConcurrent:        numberOf(agent.MaxConcurrentAgents),
		MaxConcurrentByState: byState,
		StallMS:              numberOf(codex.StallTimeoutMS),
		TurnTimeoutMS:        numberOf(codex.TurnTimeoutMS),
		ReadTimeoutMS:        numberOf(codex.ReadTimeoutMS),
	}
	settings := cstore.ProfileFactory{
		Tracker: section(definition.Tracker, inherited.Tracker, func(v runtime.FactoryDefinitionTracker, from cstore.ProfileFactoryTracker) cstore.ProfileFactoryTracker {
			return cstore.ProfileFactoryTracker{
				WriteBack: over(v.WriteBack, from.WriteBack, same[bool]),
				States: section(v.States, from.States, func(s runtime.FactoryDefinitionTrackerStates, base cstore.ProfileFactoryTrackerStates) cstore.ProfileFactoryTrackerStates {
					return cstore.ProfileFactoryTrackerStates{
						TicketReviewed: over(s.TicketReviewed, base.TicketReviewed, same[string]),
						Started:        over(s.Started, base.Started, same[string]),
						Review:         over(s.Review, base.Review, same[string]),
						Done:           over(s.Done, base.Done, same[string]),
					}
				}, statesEmpty),
				ActiveStates:   list(v.ActiveStates, from.ActiveStates),
				TerminalStates: list(v.TerminalStates, from.TerminalStates),
				RequiredLabels: list(v.RequiredLabels, from.RequiredLabels),
			}
		}, trackerEmpty),
		Landing: section(definition.Landing, inherited.Landing, func(v runtime.FactoryDefinitionLanding, from cstore.ProfileFactoryLanding) cstore.ProfileFactoryLanding {
			return cstore.ProfileFactoryLanding{
				Enabled:   over(v.Enabled, from.Enabled, same[bool]),
				CiRetries: over(v.CiRetries, from.CiRetries, number),
			}
		}, func(l cstore.ProfileFactoryLanding) bool { return l.Enabled == nil && l.CiRetries == nil }),
		// A preview left incomplete once merged stays so; the candidate's validation names the missing part.
		Preview: section(definition.Preview, inherited.Preview, func(v runtime.FactoryDefinitionPreview, from cstore.ProfileFactoryPreview) cstore.ProfileFactoryPreview {
			var port *float64
			if inherited.Preview != nil {
				port = &from.Port
			}
			preview := cstore.ProfileFactoryPreview{
				Command:      list(v.Command, from.Command),
				Routes:       list(v.Routes, from.Routes),
				ReadySeconds: over(v.ReadySeconds, from.ReadySeconds, number),
			}
			if p := over(v.Port, port, number); p != nil {
				preview.Port = *p
			}
			return preview
		}, func(p cstore.ProfileFactoryPreview) bool {
			return p.Command == nil && p.Routes == nil && p.ReadySeconds == nil && p.Port == 0
		}),
		Agent: section(definition.Agent, inherited.Agent, func(v runtime.FactoryDefinitionAgent, from cstore.ProfileFactoryAgent) cstore.ProfileFactoryAgent {
			return cstore.ProfileFactoryAgent{
				MaxTurns:          over(v.MaxTurns, from.MaxTurns, number),
				RetryBackoffMaxMS: over(v.MaxRetryBackoffMS, from.RetryBackoffMaxMS, number),
			}
		}, func(a cstore.ProfileFactoryAgent) bool { return a.MaxTurns == nil && a.RetryBackoffMaxMS == nil }),
		Hooks: section(definition.Hooks, inherited.Hooks, func(v runtime.FactoryDefinitionHooks, from cstore.ProfileFactoryHooks) cstore.ProfileFactoryHooks {
			return cstore.ProfileFactoryHooks{
				AfterCreate:  over(v.AfterCreate, from.AfterCreate, same[string]),
				BeforeRun:    over(v.BeforeRun, from.BeforeRun, same[string]),
				AfterRun:     over(v.AfterRun, from.AfterRun, same[string]),
				BeforeRemove: over(v.BeforeRemove, from.BeforeRemove, same[string]),
				TimeoutMS:    over(v.TimeoutMS, from.TimeoutMS, number),
			}
		}, func(h cstore.ProfileFactoryHooks) bool {
			return h.AfterCreate == nil && h.BeforeRun == nil && h.AfterRun == nil && h.BeforeRemove == nil && h.TimeoutMS == nil
		}),
		Metrics: section(definition.Metrics, inherited.Metrics, func(v runtime.FactoryDefinitionMetrics, from cstore.ProfileFactoryMetrics) cstore.ProfileFactoryMetrics {
			metrics := DefaultMetrics
			var goal, tension *string
			var days *float64
			if inherited.Metrics != nil {
				g, t := string(from.Goal), string(from.Tension)
				goal, tension, days = &g, &t, &from.WindowDays
			}
			if g := over(v.Goal, goal, func(g runtime.FactoryDefinitionMetricsGoal) string { return string(g) }); g != nil {
				metrics.Goal = cstore.GoalEnum(*g)
			}
			if t := over(v.Tension, tension, func(t runtime.FactoryDefinitionMetricsTension) string { return string(t) }); t != nil {
				metrics.Tension = cstore.Tension(*t)
			}
			if d := over(v.WindowDays, days, number); d != nil {
				metrics.WindowDays = *d
			}
			return metrics
		}, func(cstore.ProfileFactoryMetrics) bool { return false }),
	}
	// A UI test is one value like the tools: a declared one replaces the inherited one whole.
	settings.UITest = over(definition.UITest, inherited.UITest, func(v runtime.FactoryDefinitionUITest) cstore.ProfileFactoryUITest {
		return recast[cstore.ProfileFactoryUITest](v)
	})
	if !definition.Tools.Present {
		settings.Tools = inherited.Tools
	} else if !definition.Tools.Null {
		settings.Tools = append(cstore.Record[string]{}, definition.Tools.Value...)
	}
	return operations, settings
}

// objectPrototype are the members every JavaScript object inherits, which a lookup of an absent key finds.
var objectPrototype = map[string]bool{
	"constructor": true, "hasOwnProperty": true, "isPrototypeOf": true, "propertyIsEnumerable": true,
	"toLocaleString": true, "toString": true, "valueOf": true, "__defineGetter__": true, "__defineSetter__": true,
	"__lookupGetter__": true, "__lookupSetter__": true,
}

// section is a definition section over an inherited one: absent inherits, null clears, a map merges key by
// key and goes when nothing is left of it.
func section[D any, S any](value schemaset.Nullable[D], inherited *S, merge func(D, S) S, empty func(S) bool) *S {
	if !value.Present {
		return inherited
	}
	if value.Null {
		return nil
	}
	var from S
	if inherited != nil {
		from = *inherited
	}
	merged := merge(value.Value, from)
	if empty(merged) {
		return nil
	}
	return &merged
}

func statesEmpty(s cstore.ProfileFactoryTrackerStates) bool {
	return s.TicketReviewed == nil && s.Started == nil && s.Review == nil && s.Done == nil
}

func trackerEmpty(t cstore.ProfileFactoryTracker) bool {
	return t.WriteBack == nil && t.States == nil && t.ActiveStates == nil && t.TerminalStates == nil && t.RequiredLabels == nil
}

func numberOf(v schemaset.Nullable[int64]) *float64 {
	n, ok := v.Get()
	if !ok {
		return nil
	}
	f := float64(n)
	return &f
}

// EffectiveOperations are the settings a run, the scheduler and the poller use once defaults and the
// installation's concurrency cap are applied. StallMS is the no-output limit of the modifying and evaluating
// processes: the stricter of stall and turn silence, or 0 when the definition turned quiet-time stall
// judgement off. The contract has no type for it.
type EffectiveOperations struct {
	PollIntervalMS       float64                   `json:"pollIntervalMs"`
	MaxConcurrent        float64                   `json:"maxConcurrent"`
	MaxConcurrentByState schemaset.Record[float64] `json:"maxConcurrentByState"`
	StallMS              float64                   `json:"stallMs"`
	ReadTimeoutMS        float64                   `json:"readTimeoutMs"`
}

// Effective applies the defaults and the installation's concurrency cap to a project's operational settings;
// nil operations are the installation defaults. A polling interval a definition applied under earlier bounds is
// read within the current ones (FactoryPollMS), as a definition read now would move it.
func Effective(operations *cstore.FactoryOperations, installationConcurrency float64) EffectiveOperations {
	var ops cstore.FactoryOperations
	if operations != nil {
		ops = *operations
	}
	or := func(v *float64, fallback float64) float64 {
		if v == nil {
			return fallback
		}
		return *v
	}
	maxConcurrent := math.Min(or(ops.MaxConcurrent, installationConcurrency), installationConcurrency)
	byState := schemaset.Record[float64]{}
	for _, entry := range ops.MaxConcurrentByState {
		byState = append(byState, schemaset.Entry[float64]{Key: entry.Key, Value: math.Min(entry.Value, maxConcurrent)})
	}
	stall := 0.0
	if ops.StallMS == nil || *ops.StallMS != 0 {
		stall = math.Min(or(ops.StallMS, float64(domain.FactoryStallMS.Default)), or(ops.TurnTimeoutMS, float64(FactoryTurnTimeoutMS.Default)))
	}
	poll := or(ops.PollIntervalMS, float64(FactoryPollMS.Default))
	return EffectiveOperations{
		PollIntervalMS:       math.Max(float64(FactoryPollMS.Min), math.Min(poll, float64(FactoryPollMS.Max))),
		MaxConcurrent:        maxConcurrent,
		MaxConcurrentByState: byState,
		StallMS:              stall,
		ReadTimeoutMS:        or(ops.ReadTimeoutMS, float64(domain.FactoryReadTimeoutMS.Default)),
	}
}

// StallLimitMS is the quiet time a run's pinned stall time judges by where one is needed even with quiet-time
// stall judgement off (0 or none): how long a followed execution's status reads may go unanswered before its
// work is stopped, and the span a stall's reason names.
func StallLimitMS(stallMS *float64) float64 {
	if stallMS != nil && *stallMS > 0 {
		return *stallMS
	}
	return float64(domain.FactoryStallMS.Default)
}
