package runtime

import (
	"bytes"
	"embed"
	"encoding/json"
	"fmt"
)

// The schemas a model answers in, as `bun run contracts` writes them from the TypeScript runtime: the shape of each
// answer without the contract rules a model's structured output does not take.
//
//go:embed answers/*.json
var answerDocuments embed.FS

// AnswerSchema is the JSON Schema of the named model answer ("planOutput", "evaluationProbesOutput",
// "evaluationVerdict", "pullReview", "candidate-<kind>" or "workflowStep-<kind>"), compact. The answer itself
// is then validated against the full contract.
func AnswerSchema(name string) (json.RawMessage, error) {
	raw, err := answerDocuments.ReadFile("answers/" + name + ".json")
	if err != nil {
		return nil, fmt.Errorf("model answer schema %s: %w", name, err)
	}
	var compact bytes.Buffer
	if err := json.Compact(&compact, raw); err != nil {
		return nil, fmt.Errorf("model answer schema %s: %w", name, err)
	}
	return compact.Bytes(), nil
}
