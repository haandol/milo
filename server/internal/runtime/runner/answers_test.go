package runner

import (
	"context"
	"strings"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/hooks"
	"github.com/haandol/milo/server/internal/runtime/process"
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

// The model process that refuses its input leaves no answer: the run fails for the tool, not for an answer
// that was never given.
func TestAFailedModelProcessIsNotReportedAsAMalformedAnswer(t *testing.T) {
	input := baselineWork(t, map[string]any{"checks": []any{unitCheck()}})
	f := newVerificationHarness(t, input, hooks.Egress{}, 0)
	f.iso.codexFn = func(context.Context, codexCall) (process.Result, error) {
		return process.Result{Code: pointer(1), Stderr: "Error: turn/start failed: Input exceeds the maximum length", Terminated: true}, nil
	}
	_, err := f.runWith(nil, input)
	if codeOf(err) != contract.ToolUnavailable {
		t.Fatalf("error = %v, want %s", err, contract.ToolUnavailable)
	}
}
