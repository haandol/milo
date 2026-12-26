package runtime

import (
	"encoding/json"
	"testing"
)

// The provider refuses a structured output schema whose maxLength is over 10,000.
func TestServesEveryModelAnswerSchemaWithoutWhatAStructuredOutputRefuses(t *testing.T) {
	names := []string{"planOutput", "evaluationProbesOutput", "evaluationVerdict", "pullReview"}
	for _, kind := range []string{"baseline", "ontology", "analysis", "decision", "change", "review"} {
		names = append(names, "candidate-"+kind, "workflowStep-"+kind)
	}
	for _, name := range names {
		raw, err := AnswerSchema(name)
		if err != nil {
			t.Fatal(err)
		}
		var schema map[string]any
		if err := json.Unmarshal(raw, &schema); err != nil || schema["type"] != "object" {
			t.Fatalf("%s is not an object schema: %v", name, err)
		}
		var walk func(any)
		walk = func(node any) {
			switch value := node.(type) {
			case map[string]any:
				if limit, ok := value["maxLength"].(float64); ok && limit > 10_000 {
					t.Errorf("%s limits a text to %v characters", name, limit)
				}
				for key, child := range value {
					for _, rule := range []string{"x-milo-rules", "if", "then", "else", "not", "allOf"} {
						if key == rule {
							t.Errorf("%s carries the rule keyword %s", name, key)
						}
					}
					walk(child)
				}
			case []any:
				for _, child := range value {
					walk(child)
				}
			}
		}
		walk(schema)
	}
	if _, err := AnswerSchema("unknown"); err == nil {
		t.Error("an unknown answer has a schema")
	}
}
