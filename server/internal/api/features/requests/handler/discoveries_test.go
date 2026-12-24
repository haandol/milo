package requestshandler

import (
	"context"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

func preExisting(title string) cstore.ReviewDefect {
	yes := true
	path := "app/orders.go"
	return cstore.ReviewDefect{Summary: "summary of " + title, Title: &title, Path: &path, PreExisting: &yes,
		Evidence: []cstore.Evidence{}}
}

// The confirmed pre-existing defects of a request's pull request reviews become its discovered requests: one per
// title whatever its case and spacing, at most three over all its reviews, and none for a discovered request.
func TestPullReviewsTurnConfirmedPreExistingDefectsIntoDiscoveredRequests(t *testing.T) {
	t.Parallel()
	f := load(t)
	h := newHarness(t, f, fixtureCase{Before: 2})
	const parent = "58e52c64-3e19-43f3-b122-677767bbe5b9"
	discover := func(requestID string, defects ...cstore.ReviewDefect) {
		t.Helper()
		if err := h.store.Atomic(t.Context(), func(ctx context.Context) error {
			return DiscoverPreExisting(ctx, h.ctx, requestID, defects)
		}); err != nil {
			t.Fatal(err)
		}
	}
	discovered := func() []*cstore.WorkRequest {
		t.Helper()
		records, err := listRecords[cstore.WorkRequest](t.Context(), h.store, "requests", nil)
		if err != nil {
			t.Fatal(err)
		}
		var out []*cstore.WorkRequest
		for _, item := range values(records) {
			if origin, ok := item.Origin.Get(); ok && origin == cstore.Discovery {
				out = append(out, item)
			}
		}
		return out
	}

	discover(parent, preExisting("Old bug"), preExisting("  old   BUG "))
	first := discovered()
	if len(first) != 1 {
		t.Fatalf("%d discovered requests, want 1", len(first))
	}
	child := first[0]
	if parentID(child) != parent || child.Title != "Old bug" || child.State != cstore.Received ||
		!strings.Contains(child.Source.ObjectID, ":review-discovery:") ||
		!strings.Contains(child.Body, "summary of Old bug (app/orders.go)") {
		t.Fatalf("discovered %+v", child)
	}

	// A re-review of a new head that confirms the same defect again creates nothing.
	discover(parent, preExisting("old bug"))
	if got := len(discovered()); got != 1 {
		t.Fatalf("%d discovered requests after a re-review, want 1", got)
	}

	// The reviews of one request create three together; the fourth is only shown.
	discover(parent, preExisting("Second"), preExisting("Third"), preExisting("Fourth"))
	titles := []string{}
	for _, item := range discovered() {
		titles = append(titles, item.Title)
	}
	if len(titles) != 3 || strings.Contains(strings.Join(titles, ","), "Fourth") {
		t.Fatalf("discovered %q, want Old bug, Second and Third", titles)
	}

	// A discovered request's own pull request reviews discover nothing.
	before := len(discovered())
	discover(child.ID, preExisting("Found by the child"))
	if got := len(discovered()); got != before {
		t.Fatalf("a discovered request created %d more", got-before)
	}
}
