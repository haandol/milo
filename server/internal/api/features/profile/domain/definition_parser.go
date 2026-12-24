package profiledomain

import (
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/factory"
)

// ParseFactoryDefinition reads a factory definition's text for goal with the definition parser
// (factory.Parse), its body checked as a strict work prompt template (TemplateProblem): the valid definition,
// or the problems that refuse it. They name keys and rules, never the file's values.
func ParseFactoryDefinition(text string, goal cstore.FactoryGoal) (*factory.Parsed, []string) {
	return factory.Parse(text, goal, TemplateProblem)
}

// ReadDefinition is the validated front matter of a product definition, or false when the text is no valid
// definition: the reader the review facts read factory definitions with.
func ReadDefinition(content string) (runtime.FactoryDefinition, bool) {
	parsed, problems := ParseFactoryDefinition(content, cstore.Product)
	if problems != nil {
		return runtime.FactoryDefinition{}, false
	}
	return parsed.Definition, true
}

// ParseDefinition is the validated settings and trimmed body of a definition read for goal, or false when the
// text is no valid definition: the parser the factory loop's rules read definitions with.
func ParseDefinition(text string, goal cstore.FactoryGoal) (runtime.FactoryDefinition, string, bool) {
	parsed, problems := ParseFactoryDefinition(text, goal)
	if problems != nil {
		return runtime.FactoryDefinition{}, "", false
	}
	return parsed.Definition, parsed.Body, true
}
