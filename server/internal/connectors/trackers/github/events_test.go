package github

import (
	"net/http"
	"slices"
	"strconv"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

var credential = events.Credential{Token: "provider-secret"}

func TestPreservesIssueIdentityRevisionAndAuthentication(t *testing.T) {
	f := newFake(t, func(c call) answer {
		return ok([]any{map[string]any{
			"id": 42, "title": "Issue", "body": "Details", "created_at": at, "updated_at": at, "state": "open",
			"html_url": "https://github.com/team/repository/issues/1",
		}})
	})
	result, err := f.connector().Poll(background, f.connection(), credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	event := result.Events[0]
	if event.ObjectID != "42" || event.Revision != at || event.Kind != runtime.EventKindCreated || event.Body != "Details" {
		t.Fatalf("event %+v", event)
	}
	if got := f.requests()[0].Header.Get("authorization"); got != "Bearer provider-secret" {
		t.Fatalf("authorization %q", got)
	}
}

func githubRow(id int, updated string, pull bool) map[string]any {
	row := map[string]any{
		"id": id, "number": id, "title": "Issue", "body": "", "created_at": at, "updated_at": updated, "state": "open",
		"html_url": "https://github.com/team/repository/issues/" + strconv.Itoa(id),
	}
	if pull {
		row["pull_request"] = map[string]any{}
	}
	return row
}

func TestReadsAPageLeastRecentlyUpdatedFirstFromTheCursorAndTheNextFromHowFarThatPageReached(t *testing.T) {
	sinceSecond99, _ := js.EncodeURIComponent(seconds(99))
	f := newFake(t, func(c call) answer {
		if contains(c.Path, sinceSecond99) {
			return ok([]any{githubRow(101, later, false)})
		}
		// A full first page of 99 issues and, last, a pull request changed later.
		rows := []any{}
		for index := 0; index < 99; index++ {
			rows = append(rows, githubRow(index+1, seconds(float64(index)), false))
		}
		return ok(append(rows, githubRow(100, seconds(100), true)))
	})
	connector, config := f.connector(), f.connection()
	config.Cursor = ptr(at)
	first, err := connector.Poll(background, config, credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Events) != 99 || text(first.Cursor) != seconds(100) || !first.More {
		t.Fatalf("first %d %s %v", len(first.Events), text(first.Cursor), first.More)
	}
	config.Cursor = first.Cursor
	second, err := connector.Poll(background, config, credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if len(second.Events) != 1 || second.Events[0].ObjectID != "101" || text(second.Cursor) != later || second.More {
		t.Fatalf("second %+v", second)
	}
	sinceBefore, _ := js.EncodeURIComponent(seconds(-1))
	want := []string{
		"/repos/team/repository/issues?state=all&sort=updated&direction=asc&since=" + sinceBefore + "&per_page=100&page=1",
		"/repos/team/repository/issues?state=all&sort=updated&direction=asc&since=" + sinceSecond99 + "&per_page=100&page=1",
	}
	if got := f.paths(); !slices.Equal(got, want) {
		t.Fatalf("paths %v", got)
	}
}

func graphNode(id int, updatedAt string) map[string]any {
	return map[string]any{
		"fullDatabaseId": strconv.Itoa(id), "number": id, "title": "Issue", "body": "", "state": "OPEN",
		"url": "https://github.com/team/repository/issues/" + strconv.Itoa(id), "createdAt": at, "updatedAt": updatedAt,
		"repository": map[string]any{"nameWithOwner": "team/repository"}, "labels": map[string]any{"nodes": []any{}},
	}
}

func TestReadsAFullPageAtTheCursorTimeAgainUntilThatTimeEndedThenSweepsItByGitHubCursor(t *testing.T) {
	var f *fake
	f = newFake(t, func(c call) answer {
		if c.Path != "/graphql" {
			rows := []any{}
			for index := 0; index < 100; index++ {
				rows = append(rows, githubRow(index+1, at, false))
			}
			return ok(rows)
		}
		after := c.variables(t)["after"]
		if after == nil {
			nodes := []any{}
			for index := 0; index < 100; index++ {
				nodes = append(nodes, graphNode(index+1, at))
			}
			return ok(map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{
				"nodes": nodes, "pageInfo": map[string]any{"hasNextPage": true, "endCursor": "cursor-100"},
			}}}})
		}
		return ok(map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{
			"nodes": []any{graphNode(101, at), graphNode(102, later)}, "pageInfo": map[string]any{"hasNextPage": false, "endCursor": "cursor-102"},
		}}}})
	})
	connector, config := f.connector(), f.connection()
	config.Cursor = ptr(at)
	window := cstore.EventPollSweep{From: seconds(-1), To: seconds(2)}
	// Until the window around the cursor's second has ended by the settle time, the same page is all a poll reads.
	early := ms(window.To) + events.PollSettleMS - 1
	if waiting, err := connector.Poll(background, config, credential, events.PollOptions{Now: &early}); err != nil || text(waiting.Cursor) != at || waiting.More {
		t.Fatalf("waiting %+v %v", waiting, err)
	}
	ended := ms(window.To) + events.PollSettleMS
	started, err := connector.Poll(background, config, credential, events.PollOptions{Now: &ended})
	if err != nil {
		t.Fatal(err)
	}
	if sweep, ok := started.Sweep.Get(); text(started.Cursor) != at || !started.More || !ok || sweep.From != window.From || sweep.To != window.To || sweep.After != nil {
		t.Fatalf("started %+v", started)
	}
	config.PollSweep = started.Sweep
	first, err := connector.Poll(background, config, credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if sweep, ok := first.Sweep.Get(); len(first.Events) != 100 || text(first.Cursor) != at || !first.More || !ok || text(sweep.After) != "cursor-100" {
		t.Fatalf("first %+v", first)
	}
	config.PollSweep = first.Sweep
	last, err := connector.Poll(background, config, credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if len(last.Events) != 2 || last.Events[0].ObjectID != "101" || last.Events[1].ObjectID != "102" ||
		text(last.Cursor) != window.To || !last.More || !last.Sweep.Null {
		t.Fatalf("last %+v", last)
	}
	var sweeps []call
	for _, c := range f.requests() {
		if c.Path == "/graphql" {
			sweeps = append(sweeps, c)
		}
	}
	if len(sweeps) != 2 {
		t.Fatalf("sweeps %d", len(sweeps))
	}
	for i, after := range []any{nil, "cursor-100"} {
		got := sweeps[i].variables(t)
		if len(got) != 4 || got["owner"] != "team" || got["name"] != "repository" || got["since"] != window.From || got["after"] != after {
			t.Fatalf("variables %d: %v", i, got)
		}
		if sweeps[i].Method != http.MethodPost {
			t.Fatalf("method %s", sweeps[i].Method)
		}
	}
	if !contains(sweeps[0].query(t), "orderBy: {field: UPDATED_AT, direction: ASC}, filterBy: {since: $since}") {
		t.Fatalf("query %s", sweeps[0].query(t))
	}
}

func TestFailsASweepPageThatDoesNotMoveItsKeyOn(t *testing.T) {
	f := newFake(t, func(c call) answer {
		return ok(map[string]any{"data": map[string]any{"repository": map[string]any{"issues": map[string]any{
			"nodes": []any{map[string]any{
				"fullDatabaseId": "1", "number": 1, "title": "Issue", "state": "OPEN", "url": "https://github.com/a",
				"createdAt": at, "updatedAt": at, "labels": map[string]any{"nodes": []any{}},
			}},
			"pageInfo": map[string]any{"hasNextPage": true, "endCursor": "same"},
		}}}})
	})
	config := f.connection()
	config.Cursor = ptr(at)
	config.PollSweep = cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: cstore.EventPollSweep{From: seconds(-1), To: seconds(2), After: ptr("same")}}
	if _, err := f.connector().Poll(background, config, credential, events.PollOptions{}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
}

func TestEndsEveryProviderRequestOfAPollWithinTheTimeItIsGiven(t *testing.T) {
	block := make(chan struct{})
	f := newFake(t, func(c call) answer {
		<-block
		return ok([]any{})
	})
	// Released before the server closes, which waits for its handlers.
	t.Cleanup(func() { close(block) })
	began := time.Now()
	timeout := 50.0
	if _, err := f.connector().Poll(background, f.connection(), credential, events.PollOptions{TimeoutMS: &timeout}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
	if time.Since(began) >= 5*time.Second || len(f.requests()) != 1 {
		t.Fatalf("took %v with %d requests", time.Since(began), len(f.requests()))
	}
}
