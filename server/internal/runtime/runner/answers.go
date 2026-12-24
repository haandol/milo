package runner

import (
	"encoding/json"
	"errors"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// errMalformedAnswer is a model answer outside the schema it was asked for. It carries no runtime error
// code: the step that met it decides what follows.
var errMalformedAnswer = errors.New("the answer does not match its schema")

// The schemas Codex is asked to answer in: the contract's model answer schemas, as the TypeScript runtime gives
// them. The runner validates every answer against the full contract itself.
var (
	planOutputSchema   = answerSchema("planOutput")
	probesOutputSchema = answerSchema("evaluationProbesOutput")
	verdictSchema      = answerSchema("evaluationVerdict")
	pullReviewSchema   = answerSchema("pullReview")
)

// answerSchema is the named model answer schema. The schemas are built into the contract package, so a missing
// one is a build defect.
func answerSchema(name string) json.RawMessage {
	schema, err := contract.AnswerSchema(name)
	if err != nil {
		panic(err)
	}
	return schema
}

// candidateSchema is the answer schema of a candidate of the stage.
func candidateSchema(stage domain.Stage) json.RawMessage {
	return answerSchema("candidate-" + string(stage))
}

// stepSchema is the answer schema of a workflow step of the stage: the stage's candidate or none, and the
// step's public artifacts.
func stepSchema(stage domain.Stage) json.RawMessage {
	return answerSchema("workflowStep-" + string(stage))
}

// decodeCandidate reads a candidate of any stage as the contract defines it, with its defaults filled.
func decodeCandidate(raw []byte) (*contract.Candidate, error) {
	var candidate contract.Candidate
	if err := contract.Decode("candidate", raw, &candidate); err != nil {
		return nil, errMalformedAnswer
	}
	if candidate.Changes != nil {
		candidate.Changes = withDefaults(candidate.Changes)
	}
	return &candidate, nil
}

// parseCandidate reads a model answer as a candidate of the stage.
func parseCandidate(text string, stage domain.Stage) (*contract.Candidate, error) {
	if _, ok := parseJSON(text); !ok {
		return nil, errMalformedAnswer
	}
	candidate, err := decodeCandidate([]byte(text))
	if err != nil {
		return nil, err
	}
	if candidate.Kind != stage {
		return nil, errMalformedAnswer
	}
	return candidate, nil
}

// stepArtifact is a public artifact a workflow step reports.
type stepArtifact struct {
	ID      string
	Summary string
}

// stepResponse is a workflow step's answer.
type stepResponse struct {
	Candidate *contract.Candidate
	Artifacts []stepArtifact
}

func (r stepResponse) artifactIDs() []string {
	ids := make([]string, len(r.Artifacts))
	for i, item := range r.Artifacts {
		ids[i] = item.ID
	}
	return ids
}

// exactKeys reports whether object has exactly the keys, as a strict schema requires.
func exactKeys(object map[string]json.RawMessage, keys ...string) bool {
	if len(object) != len(keys) {
		return false
	}
	for _, key := range keys {
		if _, ok := object[key]; !ok {
			return false
		}
	}
	return true
}

// parseStepResponse reads a workflow step's answer: exactly a candidate of the stage or null, and the public
// artifacts, each an identity and a summary.
func parseStepResponse(text string, stage domain.Stage) (stepResponse, error) {
	if _, ok := parseJSON(text); !ok {
		return stepResponse{}, errMalformedAnswer
	}
	var fields map[string]json.RawMessage
	if err := json.Unmarshal([]byte(text), &fields); err != nil || !exactKeys(fields, "candidate", "artifacts") {
		return stepResponse{}, errMalformedAnswer
	}
	var response stepResponse
	if string(fields["candidate"]) != "null" {
		candidate, err := parseCandidate(string(fields["candidate"]), stage)
		if err != nil {
			return stepResponse{}, err
		}
		response.Candidate = candidate
	}
	var items []map[string]json.RawMessage
	if err := json.Unmarshal(fields["artifacts"], &items); err != nil || items == nil {
		return stepResponse{}, errMalformedAnswer
	}
	response.Artifacts = []stepArtifact{}
	for _, item := range items {
		if item == nil || !exactKeys(item, "id", "summary") ||
			contract.Validate("id", item["id"]) != nil || contract.Validate("text", item["summary"]) != nil {
			return stepResponse{}, errMalformedAnswer
		}
		var artifact stepArtifact
		_ = json.Unmarshal(item["id"], &artifact.ID)
		_ = json.Unmarshal(item["summary"], &artifact.Summary)
		response.Artifacts = append(response.Artifacts, artifact)
	}
	return response, nil
}

// trimmed applies the trim of the phases' text fields at path (a sequence of object keys, with "*" for every
// item of an array) before the schema's checks, as the plan and verdict schemas trim them.
func trimmed(value any, path ...string) {
	if len(path) == 0 {
		return
	}
	switch v := value.(type) {
	case map[string]any:
		if len(path) == 1 {
			if text, ok := v[path[0]].(string); ok {
				v[path[0]] = jsjson.Trim(text)
			}
			return
		}
		trimmed(v[path[0]], path[1:]...)
	case []any:
		if path[0] != "*" {
			return
		}
		for _, item := range v {
			trimmed(item, path[1:]...)
		}
	}
}

// decodeTrimmed reads text as the named contract document after trimming the phase text fields at paths.
func decodeTrimmed(text, name string, out any, paths ...[]string) error {
	value, ok := parseJSON(text)
	if !ok {
		return errMalformedAnswer
	}
	for _, path := range paths {
		trimmed(value, path...)
	}
	raw, err := json.Marshal(value)
	if err != nil {
		return errMalformedAnswer
	}
	if err := contract.Decode(name, raw, out); err != nil {
		return errMalformedAnswer
	}
	return nil
}

// parsePlan reads a plan phase's answer; its interfaces, test methods and problem reasons are trimmed.
func parsePlan(text string) (*contract.PlanOutput, error) {
	var plan contract.PlanOutput
	err := decodeTrimmed(text, "planOutput", &plan,
		[]string{"scenarios", "*", "interface"}, []string{"scenarios", "*", "testMethod"},
		[]string{"scenarioProblems", "*", "reason"})
	if err != nil {
		return nil, err
	}
	return &plan, nil
}

// parseVerdict reads a judge's answer; its feedback is trimmed.
func parseVerdict(text string) (*contract.EvaluationVerdict, error) {
	var verdict contract.EvaluationVerdict
	if err := decodeTrimmed(text, "evaluationVerdict", &verdict, []string{"feedback"}); err != nil {
		return nil, err
	}
	return &verdict, nil
}

// parseProbesOutput reads a probe writer's answer.
func parseProbesOutput(text string) (*contract.EvaluationProbesOutput, error) {
	var output contract.EvaluationProbesOutput
	if err := decodeTrimmed(text, "evaluationProbesOutput", &output); err != nil {
		return nil, err
	}
	return &output, nil
}

// parsePullReview reads a review's answer.
func parsePullReview(text string) (*contract.PullReview, error) {
	var review contract.PullReview
	if err := decodeTrimmed(text, "pullReview", &review); err != nil {
		return nil, err
	}
	return &review, nil
}
