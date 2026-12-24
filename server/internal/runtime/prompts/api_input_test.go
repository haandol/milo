package prompts

import (
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
)

// The control service gives an analysis of a project whose provider has no commit limit an explicit null
// providerLimits, not an absent one; the prompt states no limit for it either.
func TestAnalysisPromptStatesNoProviderCommitLimitForAnExplicitNull(t *testing.T) {
	input := work(analysisKind)
	input.ProviderLimits = runtime.Null[runtime.RuntimeWorkInputProviderLimits]()
	excludes(t, must(t)(WorkPrompt(input, WorkOptions{})), "providerLimits.commitFiles", "changed files in one commit")
}
