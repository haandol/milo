package reviewtier

import (
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func defect(summary string, preExisting bool) cstore.ReviewDefect {
	return cstore.ReviewDefect{Summary: summary, Title: &summary, PreExisting: &preExisting, Evidence: []cstore.Evidence{ev}}
}

func withDefects(defects ...cstore.ReviewDefect) func(*cstore.PullReview) {
	return func(r *cstore.PullReview) { r.Defects = defects }
}

func confirming(positions ...float64) func(*cstore.TierFacts) {
	return func(f *cstore.TierFacts) { f.PreExistingDefects = positions }
}

// A confirmed pre-existing defect changes no tier and is shown apart; an unconfirmed claim and the change's own
// defect keep the pull request above low.
func TestOnlyTheChangesOwnDefectsKeepAPullRequestAboveLow(t *testing.T) {
	t.Parallel()
	if judged := judge(facts(), review()); judged.Tier != Low {
		t.Fatalf("the fixture is %s, want low; reasons %q", judged.Tier, judged.Reasons)
	}

	judged := judge(facts(confirming(0)), review(withDefects(defect("old", true))))
	expectTier(t, judged, Low)
	if len(judged.Defects) != 0 || len(judged.PreExistingDefects) != 1 || judged.PreExistingDefects[0].Summary != "old" {
		t.Fatalf("defects %v, pre-existing %v", judged.Defects, judged.PreExistingDefects)
	}
	expectContains(t, judged.Reasons, "기존 결함 1건은 등급을 바꾸지 않습니다")

	unconfirmed := judge(facts(), review(withDefects(defect("old", true))))
	expectTier(t, unconfirmed, Medium)
	if len(unconfirmed.Defects) != 1 || unconfirmed.PreExistingDefects != nil {
		t.Fatalf("an unconfirmed claim: defects %v, pre-existing %v", unconfirmed.Defects, unconfirmed.PreExistingDefects)
	}

	mixed := judge(facts(confirming(1)), review(withDefects(defect("new", false), defect("old", true))))
	expectTier(t, mixed, Medium)
	if len(mixed.Defects) != 1 || mixed.Defects[0].Summary != "new" || len(mixed.PreExistingDefects) != 1 {
		t.Fatalf("mixed: defects %v, pre-existing %v", mixed.Defects, mixed.PreExistingDefects)
	}
}

// Facts recorded before the confirmation existed confirm nothing, so every defect of such a basis stays the
// change's own.
func TestABasisWithoutConfirmedPositionsKeepsEveryDefect(t *testing.T) {
	t.Parallel()
	judged := judge(facts(), review(withDefects(cstore.ReviewDefect{Summary: "recorded", Evidence: []cstore.Evidence{ev}})))
	expectTier(t, judged, Medium)
	if len(judged.Defects) != 1 || judged.PreExistingDefects != nil {
		t.Fatalf("defects %v, pre-existing %v", judged.Defects, judged.PreExistingDefects)
	}
}
