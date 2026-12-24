package reviewtier

import (
	"slices"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// The fixtures of the TypeScript review-tier tests: a rubric with one docs fast lane, the review revision it
// was validated with, facts of a small, fully mapped docs change inside that lane whose scenarios ran, and a
// review judging every perspective low with evidence and claiming the lane.

var ev = cstore.Evidence{Path: "docs/guide.md", Digest: "d", Quote: "guide"}

func ptr[T any](value T) *T { return &value }

func testRubric() cstore.TierRubric {
	return cstore.TierRubric{
		Business: cstore.TierRubricBusiness{CoreContexts: []string{"payments"}, CoreRules: []string{"refund-window"}},
		Complexity: cstore.TierRubricComplexity{
			Low:    cstore.TierBound{MaxLines: 10, MaxFiles: 2, MaxContexts: 1},
			Medium: cstore.TierBound{MaxLines: 100, MaxFiles: 10, MaxContexts: 2},
		},
		FixedPaths: cstore.TierRubricFixedPaths{
			Permissions: []string{}, Instructions: []string{}, Ci: []string{".github/**"}, Policy: []string{},
			Contracts: []string{"docs/adr/**"}, Infrastructure: []string{}, Storage: []string{},
		},
		ExtraHigh: []cstore.TierRubricExtraHigh{},
		FastLanes: []cstore.FastLane{{
			Name: "docs", MaxLines: 10, MaxFiles: 2, AllowedPaths: []string{"docs/**"},
			ExcludedPaths: []string{"docs/adr/**"}, Purpose: "wording", MaxImportance: cstore.MaxImportanceLow,
			RequiresOntology: false, ChangeType: "wording fix",
			AllowedEffects: []cstore.FastLaneAllowedEffect{cstore.FastLaneAllowedEffectDocumentation},
		}},
	}
}

func revision() *cstore.ReviewRevision {
	return &cstore.ReviewRevision{ProfileID: "p", ProfileRevision: 1, Model: "m"}
}

func activeRubric() *cstore.ActiveRubric {
	return &cstore.ActiveRubric{ID: "r", Revision: 1, Rubric: testRubric(), ValidatedReview: revision()}
}

func facts(over ...func(*cstore.TierFacts)) cstore.TierFacts {
	value := cstore.TierFacts{
		Complete: true, Lines: 2, Files: 1, Paths: []string{"docs/guide.md"},
		Special: []cstore.TierFactsSpecial{}, Fixed: []cstore.TierFactsFixed{}, ExtraHigh: []cstore.TierFactsExtraHigh{},
		Dependencies: cstore.TierFactsDependencies{Added: []string{}, Unknown: []string{}},
		NewPaths:     []string{},
		Boundaries: cstore.TierFactsBoundaries{
			Contexts: []string{"orders"}, Rules: []string{}, Unmapped: []string{}, Importance: cstore.ImportanceLow,
			Source: ptr(cstore.TierFactsBoundariesSourceOntology),
		},
		Similar: cstore.TierFactsSimilar{
			Verified: []cstore.SimilarLocation{}, Rejected: []cstore.TierFactsSimilarRejected{},
			Unchecked: []cstore.TierFactsSimilarUnchecked{},
			Units:     []cstore.TierFactsSimilarUnit{{Unit: "업무 경계 orders", Status: cstore.TierFactsSimilarUnitStatusMissing}},
		},
		Behaviors: cstore.TierFactsBehaviors{ScenarioIDS: []string{"s1"}, Covered: true, Unexecuted: []string{}},
		Weakening: cstore.TierFactsWeakening{
			DeletedTests: []string{}, RemovedAssertions: []string{}, RemovedChecks: []string{}, RepairedChecks: []string{},
		},
		OntologyReady: true,
	}
	for _, change := range over {
		change(&value)
	}
	return value
}

// covered is citation facts where verified covers the one unit the change touches, the orders boundary.
func covered(verified ...cstore.SimilarLocation) cstore.TierFactsSimilar {
	return cstore.TierFactsSimilar{
		Verified: verified, Rejected: []cstore.TierFactsSimilarRejected{}, Unchecked: []cstore.TierFactsSimilarUnchecked{},
		Units: []cstore.TierFactsSimilarUnit{{Unit: "업무 경계 orders", Status: cstore.TierFactsSimilarUnitStatusVerified}},
	}
}

func units(similar cstore.TierFactsSimilar, items ...cstore.TierFactsSimilarUnit) cstore.TierFactsSimilar {
	similar.Units = items
	return similar
}

func unit(name string, status cstore.TierFactsSimilarUnitStatus) cstore.TierFactsSimilarUnit {
	return cstore.TierFactsSimilarUnit{Unit: name, Status: status}
}

func location(path string) cstore.SimilarLocation {
	return cstore.SimilarLocation{Path: path, StartLine: 1, EndLine: 1, Reason: "x"}
}

func review(over ...func(*cstore.PullReview)) *cstore.PullReview {
	value := &cstore.PullReview{
		Similar: []cstore.SimilarLocation{}, FixedCategories: []cstore.PullReviewFixedCategory{},
		NewStructure: ptr(false), NewIntegration: ptr(false), NewDependency: ptr(false),
		Weakening:  cstore.PullReviewWeakening{Weakens: ptr(false), Reasons: []string{"no weakening"}, Evidence: []cstore.Evidence{ev}},
		Defects:    []cstore.ReviewDefect{},
		Importance: cstore.ImportanceLow, ImportanceEvidence: []cstore.Evidence{ev},
		Effects:       []cstore.ReviewEffect{cstore.ReviewEffectDocumentation},
		FastLane:      &cstore.PullReviewFastLane{Name: "docs", PurposeMatches: ptr(true), ChangeTypeMatches: ptr(true), Reason: "lane"},
		Uncertainties: []string{},
	}
	for _, perspective := range Perspectives {
		value.Perspectives = append(value.Perspectives, cstore.PerspectiveReview{
			Perspective: perspective, Tier: cstore.ImportanceLow, Reasons: []string{"review reason"},
			Evidence: []cstore.Evidence{ev},
		})
	}
	for _, change := range over {
		change(value)
	}
	return value
}

func outsideLane() *cstore.PullReview { return review(func(r *cstore.PullReview) { r.FastLane = nil }) }

// silent is a review that says nothing about weakening.
func silent() *cstore.PullReview {
	return review(func(r *cstore.PullReview) {
		r.Weakening = cstore.PullReviewWeakening{Reasons: []string{}, Evidence: []cstore.Evidence{}}
	})
}

// clearing is a review that says, with the evidence, that the change does not weaken.
func clearing(reason string, evidence ...cstore.Evidence) *cstore.PullReview {
	return review(func(r *cstore.PullReview) {
		r.Weakening = cstore.PullReviewWeakening{Weakens: ptr(false), Reasons: []string{reason}, Evidence: evidence}
	})
}

func withPerspective(perspective cstore.ReviewPerspective, tier cstore.Importance) func(*cstore.PullReview) {
	return func(r *cstore.PullReview) {
		for i := range r.Perspectives {
			if r.Perspectives[i].Perspective == perspective {
				r.Perspectives[i].Tier = tier
			}
		}
	}
}

type judgeOption func(*cstore.PullTierBasis, **cstore.TierFloor)

func withRubric(rubric *cstore.ActiveRubric) judgeOption {
	return func(b *cstore.PullTierBasis, _ **cstore.TierFloor) { b.Rubric = rubric }
}

func withReview(review *cstore.ReviewRevision) judgeOption {
	return func(b *cstore.PullTierBasis, _ **cstore.TierFloor) { b.Review = review }
}

func withStopped(reason string) judgeOption {
	return func(b *cstore.PullTierBasis, _ **cstore.TierFloor) { b.Stopped = &reason }
}

func withFloor(tier Tier) judgeOption {
	return func(_ *cstore.PullTierBasis, f **cstore.TierFloor) {
		*f = &cstore.TierFloor{Tier: tier, ActorID: "u", At: 1}
	}
}

// judge judges the facts and review under the active rubric and its validated review revision.
func judge(f cstore.TierFacts, a *cstore.PullReview, options ...judgeOption) cstore.PullTierJudgment {
	basis := cstore.PullTierBasis{Rubric: activeRubric(), Review: revision(), Facts: f, Assessment: a}
	var floor *cstore.TierFloor
	for _, option := range options {
		option(&basis, &floor)
	}
	return JudgeTier(&basis, floor)
}

func perspective(j cstore.PullTierJudgment, which cstore.ReviewPerspective) cstore.PerspectiveResult {
	switch which {
	case cstore.Business:
		return j.Perspectives.Business
	case cstore.Complexity:
		return j.Perspectives.Complexity
	case cstore.Novelty:
		return j.Perspectives.Novelty
	}
	return j.Perspectives.Verification
}

func expectTier(t *testing.T, j cstore.PullTierJudgment, tier Tier) {
	t.Helper()
	if j.Tier != tier || j.RequiredApprovals != float64(RequiredApprovals(tier)) {
		t.Fatalf("tier %s with %v approvals, want %s; reasons %q", j.Tier, j.RequiredApprovals, tier, j.Reasons)
	}
}

func expectPerspective(t *testing.T, j cstore.PullTierJudgment, which cstore.ReviewPerspective, tier cstore.Importance) {
	t.Helper()
	if got := perspective(j, which); got.Tier != tier {
		t.Fatalf("%s is %s, want %s; reasons %q", which, got.Tier, tier, got.Reasons)
	}
}

func expectContains(t *testing.T, texts []string, part string) {
	t.Helper()
	if !strings.Contains(strings.Join(texts, " "), part) {
		t.Fatalf("%q does not contain %q", texts, part)
	}
}

func expectHas(t *testing.T, texts []string, item string) {
	t.Helper()
	if !slices.Contains(texts, item) {
		t.Fatalf("%q does not hold %q", texts, item)
	}
}
