package reviewhandler

import (
	"context"
	"strings"
	"testing"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// escalatedPattern is a recorded accepted pattern review of one instruction_ignored cause and its profile
// proposal, with the review's evidence naming that cause as one a guidance sentence no longer answers.
func escalatedPattern(t *testing.T) any {
	t.Helper()
	for _, item := range results {
		evidence, _ := member(item, "review", "evidence").(*jsjson.Object)
		proposals := items(member(item, "raw", "proposals"))
		if member(evidence, "kind") != "pattern" || !nullish(member(item, "failure")) || len(proposals) != 1 ||
			member(proposals[0], "target") != "profile" || len(items(member(evidence, "pattern", "causes"))) != 1 ||
			items(member(evidence, "pattern", "causes"))[0] != "instruction_ignored" {
			continue
		}
		copied, err := jsjson.Parse(asJSON(item))
		if err != nil {
			t.Fatal(err)
		}
		// The review run's frozen evidence and the review's own name the cause, under the evidence's digest.
		snapshot := member(copied, "run", "reviewSnapshot").(*jsjson.Object)
		member(snapshot, "pattern").(*jsjson.Object).Set("checkRequiredCauses", []any{"instruction_ignored"})
		review := member(copied, "review").(*jsjson.Object)
		review.Set("evidence", snapshot.Clone()).Set("evidenceDigest", ReviewEvidenceDigest(snapshot))
		return copied
	}
	t.Fatal("no recorded pattern review of one instruction_ignored proposal")
	return nil
}

// accepted accepts the recorded raw assessment with its one proposal's check fields set, and answers the stored
// review.
func accepted(t *testing.T, item any, registeredCheck, noCheckReason any) *cstore.Review {
	t.Helper()
	w := resultsWorld(t, item)
	raw := member(item, "raw").(*jsjson.Object).Clone()
	proposal := items(member(raw, "proposals"))[0].(*jsjson.Object)
	proposal.Set("registeredCheck", registeredCheck).Set("noCheckReason", noCheckReason)
	var id string
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		var err error
		id, err = AcceptReview(ctx, w.ctx, member(item, "run").(*jsjson.Object), raw, false)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	stored, err := w.store.Require(t.Context(), "reviews", id)
	if err != nil {
		t.Fatal(err)
	}
	var review cstore.Review
	if err := cstore.Decode("reviews", stored, &review); err != nil {
		t.Fatal(err)
	}
	return &review
}

// A cause an activated guidance fix did not stop gets no guidance point in the next batch: a proposal with a check
// is a point that needs one, one that says why the rule cannot be checked waits for the administrator, and one with
// neither is not accepted.
func TestAPatternProposalForACauseNeedingACheckIsACheckOrWaitsForTheAdministrator(t *testing.T) {
	t.Parallel()
	item := escalatedPattern(t)

	withCheck := accepted(t, item, "node scripts/check-order.mjs verifies the rule.", nil)
	points := factoryloopdomain.ImprovementPoints(withCheck)
	if len(points) != 1 || points[0].CheckRequired == nil || !*points[0].CheckRequired || *points[0].Enforcement != cstore.Registered {
		t.Fatalf("points %+v, want one registered point that needs a check", points)
	}

	reason := "Only a person can tell whether the round looked at the scenario."
	uncheckable := accepted(t, item, nil, reason)
	if len(uncheckable.Assessment.Proposals) != 1 {
		t.Fatalf("proposals %+v, want the proposal kept for the administrator", uncheckable.Assessment.Proposals)
	}
	if got := factoryloopdomain.ImprovementPoints(uncheckable); len(got) != 0 {
		t.Fatalf("points %+v, want none: guidance is no batch point for the cause", got)
	}
	waiting := factoryloopdomain.AwaitingAdministrator(uncheckable)
	kept := uncheckable.Assessment.Proposals[0].NoCheckReason
	if len(waiting) != 1 || waiting[0] != cstore.InstructionIgnored || kept == nil || *kept != reason {
		t.Fatalf("awaiting %+v, reason %v, want the proposal waiting with its reason", waiting, kept)
	}
	if !strings.Contains(uncheckable.Assessment.Summary, "관리자 확인 대기") {
		t.Errorf("summary %q does not say the proposal waits for the administrator", uncheckable.Assessment.Summary)
	}

	neither := accepted(t, item, nil, nil)
	if len(neither.Assessment.Proposals) != 0 || len(factoryloopdomain.AwaitingAdministrator(neither)) != 0 {
		t.Fatalf("proposals %+v, want a guidance proposal without a reason refused", neither.Assessment.Proposals)
	}
}
