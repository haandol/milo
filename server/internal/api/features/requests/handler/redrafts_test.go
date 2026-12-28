package requestshandler

import (
	"context"
	"encoding/json"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// reviewScene is a store holding a proposed decision a person may review, and the requests service over it.
func reviewScene(t *testing.T) (*harness, *Requests, *cstore.User, Decision) {
	t.Helper()
	f, c := fixtureCaseNamed(t, "review: approve")
	h := newHarness(t, f, c)
	user, err := h.ctx.User(t.Context(), "admin")
	if err != nil {
		t.Fatal(err)
	}
	decisions, err := listRecords[cstore.Decision](t.Context(), h.store, "decisions", nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, decision := range decisions {
		if decision.Value.Status == cstore.DecisionStatusProposed {
			return h, NewRequests(h.ctx, directTickets{}, &approvals{ctx: h.ctx}), user, decision
		}
	}
	t.Fatal("the recorded records hold no proposed decision")
	return nil, nil, nil, Decision{}
}

func storedDecision(t *testing.T, h *harness, id string) Decision {
	t.Helper()
	decision, err := requireRecord[cstore.Decision](t.Context(), h.store, "decisions", id)
	if err != nil {
		t.Fatal(err)
	}
	return decision
}

func reviewed(decision Decision, action string, more ...any) *jsjson.Object {
	body := jsjson.Obj("revision", decision.Value.Revision, "action", action)
	for i := 0; i+1 < len(more); i += 2 {
		body.Set(more[i].(string), more[i+1])
	}
	return body
}

// A return without a usable opinion, and an approval that carries one, are refused: the candidate stays as it was.
func TestAReturnStatesAnOpinion(t *testing.T) {
	t.Parallel()
	h, requests, user, decision := reviewScene(t)
	before := string(jsjson.MustStringify(decision.Object))
	for name, body := range map[string]*jsjson.Object{
		"changes without an opinion":    reviewed(decision, "request_changes"),
		"rejection without an opinion":  reviewed(decision, "reject"),
		"a blank opinion":               reviewed(decision, "reject", "opinion", " \n\t "),
		"an opinion that is no text":    reviewed(decision, "request_changes", "opinion", 3.0),
		"an opinion past its length":    reviewed(decision, "request_changes", "opinion", strings.Repeat("가", maxOpinion+1)),
		"an approval with an opinion":   reviewed(decision, Approve, "opinion", "Looks right."),
		"an unknown field in its place": reviewed(decision, "reject", "reason", "Too broad."),
	} {
		_, err := requests.ReviewDecision(t.Context(), user, decision.Value.ProjectID, decision.Value.ID, body)
		if err == nil || codeOf(err) != string(domain.InvalidInput) {
			t.Errorf("%s: %v, want invalid_input", name, err)
		}
		if after := string(jsjson.MustStringify(storedDecision(t, h, decision.Value.ID).Object)); after != before {
			t.Errorf("%s changed the candidate:\n%s\nwant\n%s", name, after, before)
		}
	}
}

// A returned candidate keeps who returned it, how, at which revision and their opinion without the project's
// secrets; it is not approved, and the opinion stays when a later revision is approved.
func TestAReturnedCandidateKeepsTheOpinion(t *testing.T) {
	t.Parallel()
	for action, status := range map[string]cstore.DecisionStatus{
		"request_changes": cstore.ChangesRequested, "reject": cstore.DecisionStatusRejected,
	} {
		t.Run(action, func(t *testing.T) {
			t.Parallel()
			h, requests, user, decision := reviewScene(t)
			project := decision.Value.ProjectID
			returned, err := requests.ReviewDecision(t.Context(), user, project, decision.Value.ID,
				reviewed(decision, action, "opinion", "  Leave fixture-source-secret out of it.\n"))
			if err != nil {
				t.Fatal(err)
			}
			stored := storedDecision(t, h, decision.Value.ID).Value
			opinion := stored.Opinion
			if stored.Status != status || stored.ApprovedBy != nil || opinion == nil {
				t.Fatalf("status %s, approved by %v, opinion %v", stored.Status, stored.ApprovedBy, opinion)
			}
			if string(opinion.Action) != action || opinion.ActorID != user.ID || opinion.Revision != decision.Value.Revision {
				t.Fatalf("opinion %+v", opinion)
			}
			if strings.Contains(opinion.Body, "fixture-source-secret") || !strings.HasPrefix(opinion.Body, "Leave ") ||
				!strings.HasSuffix(opinion.Body, " out of it.") {
				t.Fatalf("opinion text %q", opinion.Body)
			}
			if !Returned(returned.Value) {
				t.Fatal("the returned candidate waits for no new revision")
			}
			revised, err := requests.ReviseDecision(t.Context(), user, project, decision.Value.ID, jsjson.Obj(
				"revision", stored.Revision, "body", "Name each role in the text.", "verification", []any{"The roles are named."},
				"prerequisites", stringValues(stored.Prerequisites)))
			if err != nil {
				t.Fatal(err)
			}
			if Returned(revised.Value) {
				t.Fatal("a candidate a person revised still waits for a redraft")
			}
			if _, err := requests.ReviewDecision(t.Context(), user, project, decision.Value.ID, reviewed(revised, Approve)); err != nil {
				t.Fatal(err)
			}
			approved := storedDecision(t, h, decision.Value.ID).Value
			if approved.Status != cstore.Approved || approved.Opinion == nil || *approved.Opinion != *opinion {
				t.Fatalf("status %s, opinion %+v", approved.Status, approved.Opinion)
			}
		})
	}
}

// A group is returned with one opinion, which every candidate of it keeps.
func TestAReturnedGroupSharesTheOpinion(t *testing.T) {
	t.Parallel()
	h, requests, user, decision := reviewScene(t)
	other := decision.Object.Clone().Set("id", "another-decision").Set("revision", 1.0)
	h.seed(map[string]json.RawMessage{"decisions": json.RawMessage(jsjson.MustStringify([]any{other}))})
	if _, err := requests.ReviewDecisions(t.Context(), user, decision.Value.ProjectID, jsjson.Obj("decisions", []any{
		jsjson.Obj("id", decision.Value.ID, "revision", decision.Value.Revision), jsjson.Obj("id", "another-decision", "revision", 1.0),
	}, "action", "request_changes", "opinion", "Split it by role.")); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{decision.Value.ID, "another-decision"} {
		if stored := storedDecision(t, h, id).Value; !Returned(stored) || stored.Opinion.Body != "Split it by role." {
			t.Errorf("%s: status %s, opinion %+v", id, stored.Status, stored.Opinion)
		}
	}
}

// A redraft is pending once per return: not after a run took it on, whatever became of that run, nor after the
// limits refused it, but again after the next return. A person may still start one for the same return.
func TestARedraftIsPendingOncePerReturn(t *testing.T) {
	t.Parallel()
	h, requests, user, decision := reviewScene(t)
	project := decision.Value.ProjectID
	returned, err := requests.ReviewDecision(t.Context(), user, project, decision.Value.ID,
		reviewed(decision, "reject", "opinion", "Too broad."))
	if err != nil {
		t.Fatal(err)
	}
	request, err := requireRecord[cstore.WorkRequest](t.Context(), h.store, "requests", returned.Value.RequestID)
	if err != nil {
		t.Fatal(err)
	}
	of := func(revision float64) *cstore.DecisionRedraft {
		return &cstore.DecisionRedraft{DecisionID: returned.Value.ID, Revision: revision}
	}
	now := returned.Value.Revision
	for _, test := range []struct {
		name            string
		runs            []*cstore.RunsClass
		refused         *cstore.DecisionRedraft
		pending, target bool
	}{
		{"nothing yet", []*cstore.RunsClass{{Kind: cstore.RunKindDecision}}, nil, true, true},
		{"a failed redraft of this return", []*cstore.RunsClass{{Status: cstore.RunStatusFailed, Redraft: of(now)}}, nil, false, true},
		{"a redraft of an earlier return", []*cstore.RunsClass{{Redraft: of(now - 2)}}, nil, true, true},
		{"refused for this return", nil, of(now), false, true},
		{"refused for an earlier return", nil, of(now - 2), true, true},
	} {
		request.Value.RedraftRefused = test.refused
		pending, err := PendingRedraft(t.Context(), h.store, request.Value, test.runs)
		if err != nil {
			t.Fatal(err)
		}
		target, err := RedraftTarget(t.Context(), h.store, request.Value, test.runs)
		if err != nil {
			t.Fatal(err)
		}
		if (pending != nil) != test.pending || (target != nil) != test.target {
			t.Errorf("%s: pending %v, target %v", test.name, pending != nil, target != nil)
		}
	}
}

// A candidate returned before opinions were recorded is left to a person.
func TestACandidateReturnedWithoutAnOpinionIsNotRedrafted(t *testing.T) {
	t.Parallel()
	h, _, _, decision := reviewScene(t)
	err := h.store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := putRecord[cstore.Decision](ctx, h.store, "decisions", decision.Object.Clone().Set("status", "rejected"),
			decision.Value.Revision)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	request, err := requireRecord[cstore.WorkRequest](t.Context(), h.store, "requests", decision.Value.RequestID)
	if err != nil {
		t.Fatal(err)
	}
	if target, err := RedraftTarget(t.Context(), h.store, request.Value, nil); err != nil || target != nil {
		t.Fatalf("target %v, %v", target, err)
	}
}
