package linear

import (
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

func linearIssueRow(id string, priority float64, overrides ...any) any {
	row := obj("id", id, "identifier", "ABC-"+id, "title", "Linear issue", "description", "Detail",
		"url", "https://linear.app/team/issue/ABC-1", "priority", priority, "createdAt", at, "updatedAt", later,
		"state", obj("type", "started", "name", "In Progress"), "labels", obj("nodes", list(obj("name", "Agent"))))
	for i := 0; i < len(overrides); i += 2 {
		row.Set(overrides[i].(string), overrides[i+1])
	}
	return row
}

func issuesAnswer(nodes []any, pageInfo any) string {
	return json(obj("data", obj("issues", obj("nodes", nodes, "pageInfo", pageInfo))))
}

// ticket-connectors: 'reads Linear identifiers, state names and labels, and treats priority 0 as none'.
func TestReadsIdentifiersStateNamesAndLabelsAndTreatsPriorityZeroAsNone(t *testing.T) {
	s := newServer(t, answer(issuesAnswer(list(linearIssueRow("1", 1), linearIssueRow("2", 0), linearIssueRow("3", 4)),
		obj("hasNextPage", false))))
	result, err := s.connector(t).Poll(ctx, s.connection("ABC"), events.Credential{Token: "linear-secret"}, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	priorities := []string{}
	for _, e := range result.Events {
		if e.Ticket.Priority == nil {
			priorities = append(priorities, "null")
		} else {
			priorities = append(priorities, json(*e.Ticket.Priority))
		}
	}
	if !slices.Equal(priorities, []string{"1", "null", "4"}) {
		t.Fatalf("priorities %v", priorities)
	}
	ticket := result.Events[0].Ticket
	created := 1793667600000.0 // Date.parse(at)
	if text(ticket.Identifier) != "ABC-1" || text(ticket.State) != "In Progress" || !slices.Equal(ticket.Labels, []string{"agent"}) ||
		*ticket.Priority != 1 || ticket.CreatedAt == nil || *ticket.CreatedAt != created {
		t.Fatalf("ticket %+v", ticket)
	}
}

// ticket-connectors: 'reads Linear issues by id through a nonmutating query filtered to the team'.
func TestReadsIssuesByIDThroughANonmutatingQueryFilteredToTheTeam(t *testing.T) {
	status := 200
	s := newServer(t, func(sent) (int, string) {
		return status, issuesAnswer(list(linearIssueRow("a", 2)), obj("hasNextPage", false))
	})
	connector := s.connector(t)
	found, err := connector.FetchIssues(ctx, s.connection("ABC"), events.Credential{Token: "linear-secret"}, []string{"a", "b"}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(found) != 1 || found[0].ObjectID != "a" || text(found[0].Ticket.Identifier) != "ABC-a" || *found[0].Ticket.Priority != 2 {
		t.Fatalf("found %+v", found)
	}
	request := s.requests()[0]
	if request.method != "POST" || request.vars() != `{"team":"ABC","ids":["a","b"],"after":null}` || request.authorization != "linear-secret" {
		t.Fatalf("request %+v %s", request, request.vars())
	}
	// Nonmutating: a failed read is provider_unavailable, never an unknown outcome.
	status = 500
	if _, err := connector.FetchIssues(ctx, s.connection("ABC"), events.Credential{Token: "linear-secret"}, []string{"a"}, nil, nil); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("failed read: %v", err)
	}
}

// ticket-connectors: 'fails the whole read on a provider error or a record it cannot normalize, and refuses
// other origins'.
func TestFailsTheWholeReadOnAProviderErrorOrARecordItCannotNormalizeAndRefusesOtherOrigins(t *testing.T) {
	reply := json(obj("errors", list(obj("message", "raw provider text"))))
	s := newServer(t, func(sent) (int, string) { return 200, reply })
	connector := s.connector(t)
	credential := events.Credential{Token: "t"}
	if _, err := connector.FetchIssues(ctx, s.connection("ABC"), credential, []string{"a"}, nil, nil); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("errors: %v", err)
	}
	reply = issuesAnswer(list(linearIssueRow("a", 1, "updatedAt", "never")), obj())
	if _, err := connector.FetchIssues(ctx, s.connection("ABC"), credential, []string{"a"}, nil, nil); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("unreadable time: %v", err)
	}
	s.clear()
	if _, err := connector.FetchIssues(ctx, connection("https://attacker.example", "ABC"), credential, []string{"a"}, nil, nil); code(t, err) != domain.InvalidInput {
		t.Fatalf("other origin: %v", err)
	}
	if len(s.requests()) != 0 {
		t.Fatal("asked Linear for another origin")
	}
}

// ticket-provider-answers: 'omits a Linear issue the team query no longer returns'.
func TestOmitsAnIssueTheTeamQueryNoLongerReturns(t *testing.T) {
	s := newServer(t, answer(issuesAnswer(list(obj("id", "b", "identifier", "ABC-2", "title", "Linear issue", "description", "",
		"url", "https://linear.app/team/issue/ABC-2", "priority", 0.0, "createdAt", at, "updatedAt", later,
		"state", obj("type", "completed", "name", "Done"), "labels", obj("nodes", list()))), obj("hasNextPage", false))))
	found, err := s.connector(t).FetchIssues(ctx, s.connection("ABC"), events.Credential{Token: "linear-token"}, []string{"a", "b"}, nil, nil)
	if err != nil || len(found) != 1 || found[0].ObjectID != "b" || found[0].Kind != runtime.EventKindClosed {
		t.Fatalf("%+v %v", found, err)
	}
}

// ticket-provider-answers: 'still closes the request when the issue is completed or canceled', as a re-read reads
// the issue: a completed or a canceled state is a closing.
func TestReadsACompletedOrCanceledIssueAsClosed(t *testing.T) {
	for _, state := range []any{obj("type", "completed", "name", "Done"), obj("type", "canceled", "name", "Canceled")} {
		s := newServer(t, answer(issuesAnswer(list(linearIssueRow("lin-1", 2, "state", state)), obj("hasNextPage", false))))
		found, err := s.connector(t).FetchIssues(ctx, s.connection("ABC"), events.Credential{Token: "linear-token"}, []string{"lin-1"}, nil, nil)
		if err != nil || len(found) != 1 || found[0].ObjectID != "lin-1" || found[0].Kind != runtime.EventKindClosed {
			t.Fatalf("%v: %+v %v", state, found, err)
		}
	}
}
