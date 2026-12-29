package reviewtier

import (
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The rubric cases of tests/review-rubric-validation.test.ts and tests/review-tier-rules.test.ts that judge
// what a rubric may state. Drafting and activating a rubric belong to the review feature.

// rubricJSON is the validation test's rubric as JSON members, changed by change.
func rubricJSON(t *testing.T, change func(rubric map[string]any, lane map[string]any)) []byte {
	t.Helper()
	raw, err := json.Marshal(testRubric())
	if err != nil {
		t.Fatal(err)
	}
	var rubric map[string]any
	if err := json.Unmarshal(raw, &rubric); err != nil {
		t.Fatal(err)
	}
	if change != nil {
		change(rubric, rubric["fastLanes"].([]any)[0].(map[string]any))
	}
	out, err := json.Marshal(rubric)
	if err != nil {
		t.Fatal(err)
	}
	return out
}

func expectRefused(t *testing.T, raw []byte) {
	t.Helper()
	_, err := ParseTierRubric(raw)
	var public *domain.Error
	if !errors.As(err, &public) || public.Code != domain.InvalidInput {
		t.Fatalf("accepted or failed otherwise (%v): %s", err, raw)
	}
}

func TestReadsACompleteRubric(t *testing.T) {
	rubric, err := ParseTierRubric(rubricJSON(t, nil))
	if err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(rubric, testRubric()) {
		t.Fatalf("read %+v", rubric)
	}
}

func TestRefusesARubricThatOmitsAFixedCategory(t *testing.T) {
	for _, category := range FixedCategories {
		expectRefused(t, rubricJSON(t, func(rubric, _ map[string]any) {
			delete(rubric["fixedPaths"].(map[string]any), string(category))
		}))
	}
}

func TestRefusesAFastLaneThatStatesNoAllowedImpact(t *testing.T) {
	expectRefused(t, rubricJSON(t, func(_, lane map[string]any) { delete(lane, "allowedEffects") }))
}

func TestRefusesExceptionsToTheFixedRulesAndAcceptsAnAddedEscalation(t *testing.T) {
	for key, value := range map[string]any{
		"exceptions": map[string]any{"ci": []any{".github/**"}}, "weakening": false,
		"requiredApprovals": map[string]any{"high": 0},
	} {
		expectRefused(t, rubricJSON(t, func(rubric, _ map[string]any) { rubric[key] = value }))
	}
	expectRefused(t, rubricJSON(t, func(_, lane map[string]any) { lane["maxImportance"] = "medium" }))
	for _, key := range []string{"maxLines", "maxFiles", "allowedPaths", "excludedPaths", "purpose", "changeType", "allowedEffects"} {
		expectRefused(t, rubricJSON(t, func(_, lane map[string]any) { delete(lane, key) }))
	}
	escalated := rubricJSON(t, func(rubric, _ map[string]any) {
		rubric["extraHigh"] = []any{map[string]any{"name": "billing", "paths": []any{"src/billing/**"}}}
	})
	if _, err := ParseTierRubric(escalated); err != nil {
		t.Fatal(err)
	}
}

func TestNeverLetsALaneAllowAStateConcurrencyOrStorageChange(t *testing.T) {
	for _, effect := range []string{"state", "concurrency", "storage"} {
		expectRefused(t, rubricJSON(t, func(_, lane map[string]any) { lane["allowedEffects"] = []any{"documentation", effect} }))
	}
}

func TestReadsStrictReviewOutput(t *testing.T) {
	raw, err := json.Marshal(review())
	if err != nil {
		t.Fatal(err)
	}
	if err := runtime.Validate("pullReview", raw); err != nil {
		t.Fatal(err)
	}
	var members map[string]any
	_ = json.Unmarshal(raw, &members)
	members["approve"] = true
	extra, _ := json.Marshal(members)
	if err := runtime.Validate("pullReview", extra); err == nil {
		t.Fatal("an authority-bearing extra was accepted")
	}
}

// A schema text is bounded in code points as zod counts them: a lone surrogate is one, not the three bytes it
// is stored in.
func TestASchemaTextCountsALoneSurrogateAsOneCodePoint(t *testing.T) {
	lone := jsjson.FromUTF16([]uint16{0xDC00})
	for text, want := range map[string]bool{
		strings.Repeat("a", 199) + lone: true, strings.Repeat("😀", 200): true,
		strings.Repeat("a", 200) + lone: false, "": false,
	} {
		if got := idText(text); got != want {
			t.Errorf("%d code points read as within 1 to 200: %v", jsjson.CodePoints(text), got)
		}
	}
}
