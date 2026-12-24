package approval

import (
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// soloInput is a count of a one-person project: owner is its only administrator and only reviewer, and requested the
// change. extra adds more registrations; admins more administrator members.
func soloInput(solo bool, required float64, reviews []Review, commits []Commit, extra []cstore.ProjectReviewer, admins ...string) CountInput {
	reviewers := append([]cstore.ProjectReviewer{reviewer("owner", "101", "owner@example.test")}, extra...)
	ids := []string{"owner"}
	for _, item := range extra {
		ids = append(ids, item.UserID)
	}
	ids = append(ids, admins...)
	administrators := members(append([]string{"owner"}, admins...)...)
	return CountInput{
		State:          &ReviewState{HeadSHA: "head", Complete: true, Reviews: reviews, Commits: commits},
		Required:       required,
		Reviewers:      reviewers,
		Members:        members(ids...),
		RequesterID:    ptr("owner"),
		MiloCommits:    []string{"head", "earlier"},
		Solo:           solo,
		Administrators: administrators,
	}
}

func TestSoloOffNeverCountsTheRequesterAndRecordsNothingOfIt(t *testing.T) {
	count := Count(soloInput(false, 1, []Review{approved("101", "head")}, nil, nil))
	if len(count.Approvers) != 0 || len(count.Eligible) != 0 {
		t.Fatalf("count %+v", count)
	}
	if count.SoloOperation != nil {
		t.Fatalf("solo operation shown while off: %+v", count.SoloOperation)
	}
	if len(count.Reasons) == 0 {
		t.Fatal("a reviewer shortage shows no reason")
	}
}

func TestSoloCountsTheOnlyReviewersApprovalOfTheHeadForAMediumPull(t *testing.T) {
	count := Count(soloInput(true, 1, []Review{approved("101", "head")}, nil, nil))
	if !slices.Equal(count.Approvers, []string{"owner"}) || !slices.Equal(count.Eligible, []string{"101"}) {
		t.Fatalf("count %+v", count)
	}
	if len(count.Reasons) != 0 {
		t.Fatalf("a met count shows reasons %v", count.Reasons)
	}
	if count.SoloOperation == nil || !count.SoloOperation.Applies || count.SoloOperation.Reason == "" {
		t.Fatalf("solo operation %+v", count.SoloOperation)
	}
}

func TestSoloSatisfiesAtMostOneApprovalSoAHighPullWaitsWithAReason(t *testing.T) {
	count := Count(soloInput(true, 2, []Review{approved("101", "head")}, nil, nil))
	if float64(len(count.Approvers)) >= count.Required || float64(len(count.Eligible)) >= count.Required {
		t.Fatalf("a high pull's two approvals are met by one person: %+v", count)
	}
	if !slices.Contains(count.Reasons, SoloOneApproval) {
		t.Fatalf("reasons %v", count.Reasons)
	}
}

func TestSoloNeverCountsAnApprovalOfAnEarlierHeadOrABotOrAChangeRequest(t *testing.T) {
	bot := approved("101", "head")
	bot.Bot = true
	changes := approved("101", "head")
	changes.State = ChangesRequested
	for name, review := range map[string]Review{"earlier head": approved("101", "earlier"), "bot": bot, "change request": changes} {
		if count := Count(soloInput(true, 1, []Review{review}, nil, nil)); len(count.Approvers) != 0 {
			t.Errorf("%s counted: %+v", name, count)
		}
	}
}

func TestSoloNeverCountsTheRequestersApprovalOfAHeadTheyAddedACommitTo(t *testing.T) {
	email := "owner@example.test"
	input := soloInput(true, 1, []Review{approved("101", "head")}, []Commit{{SHA: "earlier"}, {SHA: "head", AuthorEmail: &email}}, nil)
	input.MiloCommits = []string{"earlier"}
	count := Count(input)
	if len(count.Approvers) != 0 || len(count.Eligible) != 0 {
		t.Fatalf("count %+v", count)
	}
	if count.SoloOperation == nil || count.SoloOperation.Applies || count.SoloOperation.Reason != SoloAuthor {
		t.Fatalf("solo operation %+v", count.SoloOperation)
	}
}

func TestSoloStopsApplyingOnceAnotherMemberCanReview(t *testing.T) {
	second := reviewer("second", "202")
	count := Count(soloInput(true, 1, []Review{approved("101", "head")}, nil, []cstore.ProjectReviewer{second}))
	if len(count.Approvers) != 0 || !slices.Equal(count.Eligible, []string{"202"}) {
		t.Fatalf("count %+v", count)
	}
	if count.SoloOperation == nil || count.SoloOperation.Applies || count.SoloOperation.Reason != SoloOtherReviewer {
		t.Fatalf("solo operation %+v", count.SoloOperation)
	}
	// The other reviewer's approval still counts as it always does.
	met := Count(soloInput(true, 1, []Review{approved("101", "head"), approved("202", "head")}, nil, []cstore.ProjectReviewer{second}))
	if !slices.Equal(met.Approvers, []string{"second"}) {
		t.Fatalf("count %+v", met)
	}
}

func TestSoloStopsApplyingWhileAnotherPersonAdministersTheProject(t *testing.T) {
	count := Count(soloInput(true, 1, []Review{approved("101", "head")}, nil, nil, "partner"))
	if len(count.Approvers) != 0 || count.SoloOperation == nil || count.SoloOperation.Applies ||
		count.SoloOperation.Reason != SoloOtherAdmin {
		t.Fatalf("count %+v", count)
	}
}

func TestSoloNeedsTheRequesterToBeAnAdministratorWhoIsARegisteredReviewer(t *testing.T) {
	notAdmin := soloInput(true, 1, []Review{approved("101", "head")}, nil, nil)
	notAdmin.Administrators = members()
	if count := Count(notAdmin); len(count.Approvers) != 0 || count.SoloOperation.Applies || count.SoloOperation.Reason != SoloNotAdmin {
		t.Fatalf("count %+v", count)
	}
	removed := soloInput(true, 1, []Review{approved("101", "head")}, nil, nil)
	removed.Reviewers[0].Status = cstore.ProjectReviewerStatusRemoved
	if count := Count(removed); len(count.Approvers) != 0 || count.SoloOperation.Applies || count.SoloOperation.Reason != SoloNotReviewer {
		t.Fatalf("count %+v", count)
	}
	unrequested := soloInput(true, 1, []Review{approved("101", "head")}, nil, nil)
	unrequested.RequesterID = nil
	if count := Count(unrequested); count.SoloOperation.Applies || count.SoloOperation.Reason != SoloNoRequester {
		t.Fatalf("count %+v", count)
	}
}

func TestSoloCountsNothingWhileTheListsWereNotReadCompletely(t *testing.T) {
	input := soloInput(true, 1, []Review{approved("101", "head")}, nil, nil)
	input.State.Complete = false
	if count := Count(input); len(count.Approvers) != 0 {
		t.Fatalf("count %+v", count)
	}
}
