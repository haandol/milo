package linear

import (
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// event-connectors: 'reads Linear through a nonmutating authenticated GraphQL query'. A read that fails is
// provider_unavailable, never outcome_unknown, which is how a nonmutating request shows at the wire.
func TestReadsLinearThroughANonmutatingAuthenticatedGraphQLQuery(t *testing.T) {
	status := 200
	s := newServer(t, func(sent) (int, string) {
		return status, json(obj("data", obj("issues", obj(
			"nodes", list(obj("id", "linear-id", "title", "Linear issue", "description", "Detail",
				"url", "https://linear.app/team/issue/ABC-1", "createdAt", at, "updatedAt", at, "state", obj("type", "started"))),
			"pageInfo", obj("hasNextPage", false)))))
	})
	connector := s.connector(t)
	result, err := connector.Poll(ctx, s.connection("ABC"), events.Credential{Token: "linear-secret"}, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if result.Events[0].ObjectID != "linear-id" || result.Events[0].Kind != runtime.EventKindCreated {
		t.Fatalf("event %+v", result.Events[0])
	}
	request := s.requests()[0]
	if request.method != "POST" || request.path != "/graphql" || request.authorization != "linear-secret" {
		t.Fatalf("request %+v", request)
	}
	status = 500
	if _, err := connector.Poll(ctx, s.connection("ABC"), events.Credential{Token: "linear-secret"}, events.PollOptions{}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("a failed read: %v", err)
	}
}

// event-connectors: 'sweeps a Linear window in creation order after the creation time and ids it read'.
func TestSweepsAWindowInCreationOrderAfterTheCreationTimeAndIDsItRead(t *testing.T) {
	issue := func(id, createdAt string) any {
		return obj("id", id, "title", "Linear issue", "url", "https://linear.app/team/issue/"+id, "createdAt", createdAt,
			"updatedAt", at, "state", obj())
	}
	s := newServer(t, answer(json(obj("data", obj("issues", obj(
		"nodes", list(issue("lin-8", seconds(-50)), issue("lin-9", seconds(-40)), issue("lin-10", seconds(-40))),
		"pageInfo", obj("hasNextPage", true, "hasPreviousPage", false)))))))
	config := s.connection("ABC")
	cursor := at
	config.Cursor = &cursor
	sweep := cstore.EventPollSweep{From: seconds(-1), To: seconds(1), After: ptr(seconds(-60) + " lin-7")}
	config.PollSweep = cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: sweep}
	result, err := s.connector(t).Poll(ctx, config, events.Credential{Token: "linear-secret"}, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	next, ok := result.Sweep.Get()
	if text(result.Cursor) != at || !result.More || !ok || next.From != sweep.From || next.To != sweep.To ||
		text(next.After) != seconds(-40)+" lin-9,lin-10" {
		t.Fatalf("result %+v %+v", result, next)
	}
	request := s.requests()[0]
	want := `{"filter":{"team":{"key":{"eq":"ABC"}},"updatedAt":{"gte":"` + seconds(-1) + `","lt":"` + seconds(1) +
		`"},"createdAt":{"gte":"` + seconds(-60) + `"},"id":{"nin":["lin-7"]}},"first":100}`
	if request.vars() != want {
		t.Fatalf("variables %s\nwant %s", request.vars(), want)
	}
	if !contains(request.query, "orderBy: createdAt") {
		t.Fatalf("query %s", request.query)
	}
}

// event-connectors: 'asks Linear for the changes since the cursor by update time, and for the last page
// instead when the first lists its newest change first'.
func TestAsksForTheChangesSinceTheCursorAndForTheLastPageWhenTheFirstListsItsNewestFirst(t *testing.T) {
	issue := func(id, updatedAt string) any {
		return obj("id", id, "title", "Linear issue", "description", "", "url", "https://linear.app/team/issue/"+id,
			"createdAt", at, "updatedAt", updatedAt, "state", obj("type", "started"))
	}
	s := newServer(t, func(request sent) (int, string) {
		if request.variables.Has("last") {
			return 200, json(obj("data", obj("issues", obj("nodes", list(issue("b", seconds(2)), issue("a", seconds(1))),
				"pageInfo", obj("hasNextPage", false, "hasPreviousPage", true)))))
		}
		return 200, json(obj("data", obj("issues", obj("nodes", list(issue("z", later), issue("y", seconds(50))),
			"pageInfo", obj("hasNextPage", true, "hasPreviousPage", false)))))
	})
	config := s.connection("ABC")
	cursor := at
	config.Cursor = &cursor
	result, err := s.connector(t).Poll(ctx, config, events.Credential{Token: "linear-secret"}, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(ids(result.Events), []string{"a", "b"}) || text(result.Cursor) != seconds(2) || !result.More {
		t.Fatalf("result %v %s %v", ids(result.Events), text(result.Cursor), result.More)
	}
	filter := `{"team":{"key":{"eq":"ABC"}},"updatedAt":{"gte":"` + seconds(-1) + `"}}`
	requests := s.requests()
	if len(requests) != 2 || requests[0].vars() != `{"filter":`+filter+`,"first":100}` || requests[1].vars() != `{"filter":`+filter+`,"last":100}` {
		t.Fatalf("variables %v", requests)
	}
	if !contains(requests[0].query, "orderBy: updatedAt, filter: $filter") {
		t.Fatalf("query %s", requests[0].query)
	}
}

// event-connectors: 'reads on from a Linear page listed least recently updated first without asking again'.
func TestReadsOnFromAPageListedLeastRecentlyUpdatedFirstWithoutAskingAgain(t *testing.T) {
	s := newServer(t, answer(json(obj("data", obj("issues", obj(
		"nodes", list(
			obj("id", "a", "title", "A", "url", "https://linear.app/a", "createdAt", at, "updatedAt", seconds(1), "state", obj()),
			obj("id", "b", "title", "B", "url", "https://linear.app/b", "createdAt", at, "updatedAt", seconds(2), "state", obj())),
		"pageInfo", obj("hasNextPage", true, "endCursor", "cursor-b")))))))
	config := s.connection("ABC")
	cursor := at
	config.Cursor = &cursor
	result, err := s.connector(t).Poll(ctx, config, events.Credential{Token: "linear-secret"}, events.PollOptions{})
	if err != nil || text(result.Cursor) != seconds(2) || !result.More || len(s.requests()) != 1 {
		t.Fatalf("%+v %v %d", result, err, len(s.requests()))
	}
}
