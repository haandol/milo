package runshandler

import (
	"context"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The reasons a plan reports a scenario for are shown on the ticket: they are kept without the project's secrets.
func TestPlanningReasonsAreKeptWithoutSecrets(t *testing.T) {
	t.Parallel()
	const secret = "plan-reason-secret-value"
	calls := recordedCalls(t, "acceptPlan", func(item *jsjson.Object) bool {
		after := recordedRun(item, "after")
		return after != nil && text(after, "stage") == "scope_review" &&
			len(items(field(item, "args", "result", "plan", "scenarioProblems"))) > 0
	})
	item := calls[0]
	r := newCandidateReplay(t, item, nil)
	project := text(r.storedRun(t, item), "projectId")
	if err := r.store.Atomic(t.Context(), func(ctx context.Context) error {
		return r.store.SaveSecret(ctx, project, "secret", store.Credential{Token: secret})
	}); err != nil {
		t.Fatal(err)
	}
	result := at(item, "args", "result").(*jsjson.Object).Clone()
	problem := items(at(result, "plan", "scenarioProblems"))[0].(*jsjson.Object).Clone().Set("reason", "It needs "+secret+" to run.")
	result.Set("plan", at(result, "plan").(*jsjson.Object).Clone().Set("scenarioProblems", []any{problem}))
	if err := r.results.AcceptPlan(t.Context(), text(item, "args", "id"), result); err != nil {
		t.Fatal(err)
	}
	reason := text(items(at(r.storedRun(t, item), "planReview", "problems"))[0], "reason")
	if !strings.HasPrefix(reason, "It needs ") || strings.Contains(reason, secret) {
		t.Fatalf("the kept reason is %q", reason)
	}
}
