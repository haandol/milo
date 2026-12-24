// Package cause holds the failure causes a review assigns to each finding and what each lets change: unclear
// requirements change the analysis, decisions or scenarios; missing or wrong business knowledge changes the
// business model or a decision; an ignored instruction, a missing environment or an inefficient procedure
// changes the profile only through a pattern review; an inaccurate evaluation changes an evaluation case, which
// the administrator reviews and may archive, so it makes no change candidate; an incidental or unexplained
// failure changes nothing.
package cause

import (
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// FailureCauses are the causes a review assigns, in the order the contract lists them.
var FailureCauses = []cstore.Cause{cstore.RequirementUnclear, cstore.KnowledgeGap, cstore.InstructionIgnored,
	cstore.EnvironmentGap, cstore.EvaluationInaccurate, cstore.WorkflowInefficient, cstore.Incidental}

// ProposalTarget is what a change candidate proposes to change. The store contract has no type of its own for
// it: a proposal keeps it as text.
type ProposalTarget string

// The proposal targets.
const (
	Ontology ProposalTarget = "ontology"
	Profile  ProposalTarget = "profile"
	Decision ProposalTarget = "decision"
	Baseline ProposalTarget = "baseline"
)

// Targets are the proposal targets each failure cause allows a change candidate for; a cause outside
// FailureCauses allows none.
var Targets = map[cstore.Cause][]ProposalTarget{
	cstore.RequirementUnclear:   {Decision},
	cstore.KnowledgeGap:         {Ontology, Decision, Baseline},
	cstore.InstructionIgnored:   {Profile},
	cstore.EnvironmentGap:       {Profile},
	cstore.EvaluationInaccurate: {},
	cstore.WorkflowInefficient:  {Profile},
	cstore.Incidental:           {},
}

// Allows reports whether the cause allows a change candidate for the target.
func Allows(cause cstore.Cause, target ProposalTarget) bool {
	return slices.Contains(Targets[cause], target)
}

// PatternCauses are the causes whose remedy is the execution method; they recur across requests before any
// profile changes.
var PatternCauses = []cstore.Cause{cstore.InstructionIgnored, cstore.EnvironmentGap, cstore.WorkflowInefficient}

// PatternMinRequests is how many distinct logical requests must show the same cause before a profile changes.
const PatternMinRequests = 2

// MeaningCauses are the business-meaning causes: a workflow step they require may travel with the meaning
// change of one request.
var MeaningCauses = []cstore.Cause{cstore.RequirementUnclear, cstore.KnowledgeGap}
