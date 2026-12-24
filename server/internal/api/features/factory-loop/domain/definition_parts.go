package factoryloopdomain

import (
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// DefaultMetrics is both loops' default tension: the share of ended requests that merged against tokens and
// active time, over seven days (see factory.DefaultMetrics).
var DefaultMetrics = cstore.FactoryLoopDefinitionMetrics(factory.DefaultMetrics)

// factoryTurnTimeoutMS is the default of a turn's time limit.
var factoryTurnTimeoutMS = int64(factory.FactoryTurnTimeoutMS.Default)

// DefinitionParser reads a factory definition's text for the given goal as the definition parser does: the
// validated settings of its front matter and its trimmed body, or false when the text is no valid definition.
// The caller supplies it (the profile feature's parser); the rules here never read YAML themselves.
type DefinitionParser func(text string, goal cstore.FactoryGoal) (definition runtime.FactoryDefinition, body string, ok bool)

// onceEach parses each text it is asked for once, with the product goal, as one judgement of a batch reads
// each definition text it meets.
func onceEach(parse DefinitionParser) func(text string) (runtime.FactoryDefinition, string, bool) {
	type result struct {
		definition runtime.FactoryDefinition
		body       string
		ok         bool
	}
	parsed := map[string]result{}
	return func(text string) (runtime.FactoryDefinition, string, bool) {
		item, seen := parsed[text]
		if !seen {
			item.definition, item.body, item.ok = parse(text, cstore.Product)
			parsed[text] = item
		}
		return item.definition, item.body, item.ok
	}
}

// definitionOperations is the operational part of a validated definition (see factory.FactoryDefinitionParts).
func definitionOperations(definition runtime.FactoryDefinition) cstore.FactoryOperations {
	operations, _ := factory.FactoryDefinitionParts(definition, cstore.ProfileFactory{})
	return operations
}

// loopParts are the settings of a definition a factory loop adopts beside its limits, checks and schedule.
type loopParts struct {
	Agent   *cstore.FactoryLoopDefinitionAgent   `json:"agent,omitzero"`
	Hooks   *cstore.FactoryLoopDefinitionHooks   `json:"hooks,omitzero"`
	Tools   cstore.Record[string]                `json:"tools,omitzero"`
	Metrics *cstore.FactoryLoopDefinitionMetrics `json:"metrics,omitzero"`
}

// definitionParts are the definition's agent limits, hooks, tools and metrics over the inherited ones, as the
// factory definition's adopted settings merge them (see factory.FactoryDefinitionParts): a key the definition
// leaves out keeps the inherited value at every level, a key written empty clears it, a section left with no
// value is none, and the metrics the definition sets are filled from the inherited pair and then the defaults.
func definitionParts(definition runtime.FactoryDefinition, inherited loopParts) loopParts {
	_, settings := factory.FactoryDefinitionParts(definition, cstore.ProfileFactory{
		Agent:   (*cstore.ProfileFactoryAgent)(inherited.Agent),
		Hooks:   (*cstore.ProfileFactoryHooks)(inherited.Hooks),
		Tools:   inherited.Tools,
		Metrics: (*cstore.ProfileFactoryMetrics)(inherited.Metrics),
	})
	return loopParts{
		Agent:   (*cstore.FactoryLoopDefinitionAgent)(settings.Agent),
		Hooks:   (*cstore.FactoryLoopDefinitionHooks)(settings.Hooks),
		Tools:   settings.Tools,
		Metrics: (*cstore.FactoryLoopDefinitionMetrics)(settings.Metrics),
	}
}
