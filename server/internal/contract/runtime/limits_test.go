package runtime

import (
	"encoding/json"
	"slices"
	"testing"
)

// The bounds are the ones the contract documents state, so the Go constants cannot drift from the schema.
func TestLimitsMatchTheContractDocuments(t *testing.T) {
	for name, tc := range map[string]struct {
		document, pointer string
		want              int
	}{
		"input":  {"runtimeStart.json", "bytes", InputMaxBytes},
		"output": {"runtimeStart.json", "maxBytes", OutputMaxBytes},
	} {
		raw, err := documents.ReadFile("schema/" + tc.document)
		if err != nil {
			t.Fatal(err)
		}
		if !hasMaximum(raw, tc.pointer, tc.want) {
			t.Errorf("%s: no %q property with maximum %d in %s", name, tc.pointer, tc.want, tc.document)
		}
	}
}

// The UI test lane's bounds are the ones the contract documents state, at the place each one bounds.
func TestUITestLimitsMatchTheContractDocuments(t *testing.T) {
	t.Parallel()
	inReport := func(keys ...string) []string { return slices.Concat([]string{"properties", "uiReport"}, keys) }
	steps := []string{"properties", "results", "items", "properties", "candidate", "properties", "steps"}
	for name, tc := range map[string]struct {
		document, keyword string
		path              []string
		want              int
	}{
		"tests sent":        {"runtimeWorkInput.json", "maxItems", []string{"properties", "evaluationUiTests"}, UITestsMax},
		"tests reported":    {"runtimeWorkResult.json", "maxItems", inReport("properties", "tests"), UITestsMax},
		"results":           {"runtimeWorkResult.json", "maxItems", inReport("properties", "results"), UITestsMax},
		"steps of a test":   {"uiTest.json", "maxItems", []string{"properties", "steps"}, UITestStepsMax},
		"steps of a result": {"runtimeWorkResult.json", "maxItems", inReport(steps...), UITestStepsMax + UILoginStepsMax},
		"captures":          {"runtimeWorkResult.json", "maxItems", inReport("properties", "screens"), UIScreensMax},
		"capture length":    {"runtimeWorkResult.json", "maxLength", inReport("properties", "screens", "items", "properties", "png"), UIScreenBase64Max},
	} {
		raw, err := documents.ReadFile("schema/" + tc.document)
		if err != nil {
			t.Fatal(err)
		}
		var document any
		if err := json.Unmarshal(raw, &document); err != nil {
			t.Fatal(err)
		}
		if got, ok := keywordAt(document, tc.keyword, tc.path); !ok || got != tc.want {
			t.Errorf("%s: %s at %v of %s is %d (found %v), want %d", name, tc.keyword, tc.path, tc.document, got, ok, tc.want)
		}
	}
	// The largest capture's base64 holds PreviewMaxBytes and no byte more.
	if UIScreenBase64Max < PreviewMaxBytes*4/3 || UIScreenBase64Max-4 >= PreviewMaxBytes*4/3 {
		t.Errorf("UIScreenBase64Max %d is not the base64 length of %d bytes", UIScreenBase64Max, PreviewMaxBytes)
	}
}

// keywordAt is the integer keyword of the schema at path, a list of the keys to follow; a nullable value's
// alternatives (anyOf) are followed into the one that has the next key.
func keywordAt(node any, keyword string, path []string) (int, bool) {
	object, ok := node.(map[string]any)
	if !ok {
		return 0, false
	}
	if len(path) == 0 {
		if got, ok := object[keyword].(float64); ok {
			return int(got), true
		}
	} else if next, ok := object[path[0]]; ok {
		return keywordAt(next, keyword, path[1:])
	}
	alternatives, _ := object["anyOf"].([]any)
	for _, alternative := range alternatives {
		if got, ok := keywordAt(alternative, keyword, path); ok {
			return got, true
		}
	}
	return 0, false
}

// hasMaximum reports whether any property named name in the schema has the given maximum.
func hasMaximum(raw []byte, name string, maximum int) bool {
	var document any
	if err := json.Unmarshal(raw, &document); err != nil {
		return false
	}
	var walk func(node any) bool
	walk = func(node any) bool {
		switch value := node.(type) {
		case map[string]any:
			if properties, ok := value["properties"].(map[string]any); ok {
				if property, ok := properties[name].(map[string]any); ok {
					if got, ok := property["maximum"].(float64); ok && int(got) == maximum {
						return true
					}
				}
			}
			for _, child := range value {
				if walk(child) {
					return true
				}
			}
		case []any:
			for _, child := range value {
				if walk(child) {
					return true
				}
			}
		}
		return false
	}
	return walk(document)
}
