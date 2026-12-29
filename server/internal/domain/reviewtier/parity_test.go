package reviewtier

import (
	"encoding/json"
	"os"
	"reflect"
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// typescriptTiers is testdata/typescript-tiers.json: what the TypeScript review-tier rules answered for fixed
// inputs, the recorded TypeScript behavior.
type typescriptTiers struct {
	Judgments []struct {
		Name     string               `json:"name"`
		Basis    cstore.PullTierBasis `json:"basis"`
		Floor    *cstore.TierFloor    `json:"floor"`
		Judgment json.RawMessage      `json:"judgment"`
	} `json:"judgments"`
	Paths []struct {
		Path               string                 `json:"path"`
		Test               bool                   `json:"test"`
		CiPipeline         bool                   `json:"ciPipeline"`
		CheckConfiguration bool                   `json:"checkConfiguration"`
		Documentation      bool                   `json:"documentation"`
		Protected          bool                   `json:"protected"`
		Sensitive          bool                   `json:"sensitive"`
		Categories         []cstore.FixedCategory `json:"categories"`
	} `json:"paths"`
	Globs   [][3]any `json:"globs"`
	Rubrics [][2]any `json:"rubrics"`
	Reviews [][2]any `json:"reviews"`
}

func loadTypescriptTiers(t *testing.T) typescriptTiers {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-tiers.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture typescriptTiers
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	return fixture
}

// asJSON reads a value back as generic JSON, so values compare by content whatever their key order.
func asJSON(t *testing.T, value any) any {
	t.Helper()
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	var out any
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func TestJudgesEveryRecordedCaseAsTypeScriptDoes(t *testing.T) {
	fixture := loadTypescriptTiers(t)
	if len(fixture.Judgments) < 100 {
		t.Fatalf("only %d recorded judgments", len(fixture.Judgments))
	}
	for _, item := range fixture.Judgments {
		got := asJSON(t, JudgeTier(&item.Basis, item.Floor)).(map[string]any)
		// The caller fixes a judgment to its remote state; the synthesis leaves those fields empty.
		for _, key := range []string{"headSha", "fingerprint", "at"} {
			delete(got, key)
		}
		want := asJSON(t, item.Judgment)
		if !reflect.DeepEqual(got, want) {
			gotText, _ := json.MarshalIndent(got, "", " ")
			wantText, _ := json.MarshalIndent(want, "", " ")
			t.Errorf("%s:\n got %s\nwant %s", item.Name, gotText, wantText)
		}
	}
}

func TestClassifiesPathsAsTypeScriptDoes(t *testing.T) {
	for _, item := range loadTypescriptTiers(t).Paths {
		got := []bool{
			domain.IsTestPath(item.Path), domain.IsCiPipelinePath(item.Path), domain.IsCheckConfigurationPath(item.Path),
			domain.IsDocumentationPath(item.Path), domain.IsProtectedPath(item.Path), domain.IsSensitivePath(item.Path),
		}
		want := []bool{item.Test, item.CiPipeline, item.CheckConfiguration, item.Documentation, item.Protected, item.Sensitive}
		if !slices.Equal(got, want) {
			t.Errorf("%q: test, CI, check configuration, documentation, protected, sensitive = %v, want %v", item.Path, got, want)
		}
		if categories := BuiltInFixedCategories(item.Path); !slices.Equal(categories, item.Categories) {
			t.Errorf("%q: categories %v, want %v", item.Path, categories, item.Categories)
		}
	}
}

func TestMatchesGlobsAsTypeScriptDoes(t *testing.T) {
	for _, item := range loadTypescriptTiers(t).Globs {
		path, pattern, want := item[0].(string), item[1].(string), item[2].(bool)
		if got := domain.MatchesPath(path, pattern); got != want {
			t.Errorf("MatchesPath(%q, %q) = %v, want %v", path, pattern, got, want)
		}
	}
}

func TestAcceptsRubricsAndReviewsAsTypeScriptDoes(t *testing.T) {
	fixture := loadTypescriptTiers(t)
	for _, item := range fixture.Rubrics {
		text, want := item[0].(string), item[1].(bool)
		if _, err := ParseTierRubric([]byte(text)); (err == nil) != want {
			t.Errorf("rubric accepted = %v, want %v: %.300s", err == nil, want, text)
		}
	}
	for _, item := range fixture.Reviews {
		text, want := item[0].(string), item[1].(bool)
		if predatesDefectTitles(t, text) {
			want = false
		}
		if err := runtime.Validate("pullReview", []byte(text)); (err == nil) != want {
			t.Errorf("review accepted = %v, want %v: %.300s", err == nil, want, text)
		}
	}
}

// predatesDefectTitles reports whether a recorded review states a defect without its title or without whether it
// is pre-existing. The recording accepts such a review; the contract has since required both.
func predatesDefectTitles(t *testing.T, text string) bool {
	t.Helper()
	var review struct {
		Defects []map[string]json.RawMessage `json:"defects"`
	}
	if json.Unmarshal([]byte(text), &review) != nil {
		return false // a recorded review of another shape, which both refuse
	}
	return slices.ContainsFunc(review.Defects, func(defect map[string]json.RawMessage) bool {
		return defect["title"] == nil || defect["preExisting"] == nil
	})
}
