package runner

import (
	"strings"
	"testing"
)

// reviewWith is a complete review answer whose defects are the given JSON list.
func reviewWith(defects string) string {
	return `{"perspectives": [], "similar": [], "fixedCategories": [], "newStructure": null, "newIntegration": null,
		"newDependency": null, "weakening": {"weakens": null, "reasons": [], "evidence": []}, "defects": ` + defects + `,
		"importance": "unknown", "importanceEvidence": [], "effects": [], "fastLane": null, "uncertainties": []}`
}

// The review marks every defect pre-existing or not and titles it; an answer whose defect says neither is rejected.
func TestAReviewDefectMustSayWhetherItIsPreExisting(t *testing.T) {
	t.Parallel()
	complete := `[{"summary": "s", "path": null, "evidence": [], "title": "t", "preExisting": true}]`
	review, err := parsePullReview(reviewWith(complete))
	if err != nil {
		t.Fatalf("a complete defect was rejected: %v", err)
	}
	if got := review.Defects[0]; !got.PreExisting || got.Title != "t" {
		t.Fatalf("parsed %+v", got)
	}
	for _, defects := range []string{
		`[{"summary": "s", "path": null, "evidence": [], "title": "t"}]`,
		`[{"summary": "s", "path": null, "evidence": [], "preExisting": false}]`,
		`[{"summary": "s", "path": null, "evidence": [], "title": "", "preExisting": false}]`,
		`[{"summary": "s", "path": null, "evidence": [], "title": "` + strings.Repeat("t", 201) + `", "preExisting": false}]`,
	} {
		if _, err := parsePullReview(reviewWith(defects)); err == nil {
			t.Fatalf("accepted %s", defects)
		}
	}
}
