package reviewdomain

import (
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func snapshotOf(files map[string]string) *SourceSnapshot {
	snapshot := &SourceSnapshot{Complete: true, Files: []runtime.RuntimeSnapshotFile{}}
	for path, content := range files {
		text := content
		snapshot.Files = append(snapshot.Files, runtime.RuntimeSnapshotFile{
			Path: path, Digest: "digest:" + content, Content: &text, Encoding: runtime.Utf8,
			Kind: runtime.RuntimeSnapshotFileKindText,
		})
	}
	return snapshot
}

func claimed(preExisting bool, evidence ...cstore.Evidence) cstore.ReviewDefect {
	title := "old bug"
	return cstore.ReviewDefect{Summary: "s", Title: &title, PreExisting: &preExisting, Evidence: evidence}
}

// The control service confirms a pre-existing claim only when every quote is in the head's file with its digest
// and in the base commit's file of the same path; any other defect stays the change's own.
func TestConfirmsAPreExistingDefectOnlyWhenEveryQuoteIsAtTheBaseAndTheHead(t *testing.T) {
	t.Parallel()
	headText := "func old() { return 1 }\nfunc added() { return 2 }\n"
	head := snapshotOf(map[string]string{"app/orders.go": headText, "app/other.go": "other"})
	base := snapshotOf(map[string]string{"app/orders.go": "func old() { return 1 }\n"})
	old := cstore.Evidence{Path: "app/orders.go", Digest: "digest:" + headText, Quote: "func old() { return 1 }"}
	added := cstore.Evidence{Path: "app/orders.go", Digest: "digest:" + headText, Quote: "func added() { return 2 }"}
	onlyHead := cstore.Evidence{Path: "app/other.go", Digest: "digest:other", Quote: "other"}
	wrongDigest := cstore.Evidence{Path: "app/orders.go", Digest: "digest:stale", Quote: "func old() { return 1 }"}
	defects := []cstore.ReviewDefect{
		claimed(true, old),         // 0: confirmed
		claimed(true, added),       // 1: the quote is not at the base
		claimed(true, old, added),  // 2: one quote is not at the base
		claimed(true),              // 3: no quote
		claimed(false, old),        // 4: the review says it is the change's own
		claimed(true, onlyHead),    // 5: the base lacks the file
		claimed(true, wrongDigest), // 6: the head quote's digest does not match
		{Summary: "recorded before", Evidence: []cstore.Evidence{old}}, // 7: no claim at all
		claimed(true, old), // 8: confirmed
	}
	if got, want := PreExistingDefects(defects, base, head), []float64{0, 8}; !reflect.DeepEqual(got, want) {
		t.Fatalf("confirmed %v, want %v", got, want)
	}
	unread := &SourceSnapshot{Complete: false, Files: []runtime.RuntimeSnapshotFile{}}
	if got := PreExistingDefects(defects, unread, head); got != nil {
		t.Fatalf("an unread base confirmed %v", got)
	}
	if got := PreExistingDefects(defects, base, unread); got != nil {
		t.Fatalf("an unread head confirmed %v", got)
	}
}

// The facts carry the confirmed positions, so the judgment and the stored basis see the same split.
func TestReviewFactsRecordTheConfirmedPreExistingDefects(t *testing.T) {
	t.Parallel()
	headText := "func old() { return 1 }\n"
	input := &FactInput{
		Base: *snapshotOf(map[string]string{"app/orders.go": headText}),
		Head: *snapshotOf(map[string]string{"app/orders.go": headText}),
		Defects: []cstore.ReviewDefect{
			claimed(false, cstore.Evidence{Path: "app/orders.go", Digest: "digest:" + headText, Quote: "old"}),
			claimed(true, cstore.Evidence{Path: "app/orders.go", Digest: "digest:" + headText, Quote: "old"}),
		},
	}
	facts := ReviewFacts(input, Readers{YAML: func(string) (any, bool) { return nil, false }})
	if want := []float64{1}; !reflect.DeepEqual(facts.PreExistingDefects, want) {
		t.Fatalf("facts confirmed %v, want %v", facts.PreExistingDefects, want)
	}
}

// The comment shows confirmed pre-existing defects apart from the change's own, and marks a pre-existing claim
// it could not confirm.
func TestTheTierCommentShowsPreExistingDefectsApart(t *testing.T) {
	t.Parallel()
	path := "app/orders.go"
	own, unconfirmed, confirmed := claimed(false), claimed(true), claimed(true)
	own.Summary, unconfirmed.Summary, confirmed.Summary = "new bug", "claimed old bug", "old bug"
	confirmed.Path = &path
	judgment := &cstore.PullTierJudgment{
		Status: cstore.Judged, Judged: cstore.PullTierLabelMedium, Tier: cstore.PullTierLabelMedium, RequiredApprovals: 1,
		Defects: []cstore.ReviewDefect{own, unconfirmed}, PreExistingDefects: []cstore.ReviewDefect{confirmed},
	}
	body := TierCommentBody(judgment, nil, nil)
	for _, part := range []string{
		"### 결함 의심\n- new bug\n- claimed old bug — 기존 결함 표시를 기준 커밋에서 확인하지 못했습니다.",
		"### 기존 결함\n이 변경 전부터 기준 커밋에 있던 결함입니다. 등급을 바꾸지 않습니다.\n- old bug (app/orders.go)",
	} {
		if !strings.Contains(body, part) {
			t.Fatalf("the comment lacks %q:\n%s", part, body)
		}
	}
}
