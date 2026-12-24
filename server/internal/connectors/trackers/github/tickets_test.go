package github

import (
	"net/http"
	"net/http/httptest"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func ticketIssue(overrides map[string]any) map[string]any {
	row := map[string]any{
		"id": 42, "number": 7, "title": "Issue", "body": "Details", "created_at": at, "updated_at": later, "state": "open",
		"labels":   []any{map[string]any{"name": " Milo "}, map[string]any{"name": "bug"}, "MILO"},
		"html_url": "https://github.com/team/repository/issues/7",
	}
	for key, value := range overrides {
		row[key] = value
	}
	return row
}

// graphqlIssue is an issue as GitHub's GraphQL API answers it: state in capitals, the database id as a string.
func graphqlIssue(overrides map[string]any) map[string]any {
	row := map[string]any{
		"fullDatabaseId": "42", "number": 7, "title": "Issue", "body": "Details", "state": "OPEN",
		"url": "https://github.com/team/repository/issues/7", "createdAt": at, "updatedAt": later,
		"repository": map[string]any{"nameWithOwner": "team/repository"},
		"labels":     map[string]any{"nodes": []any{map[string]any{"name": " Milo "}, map[string]any{"name": "bug"}}},
	}
	for key, value := range overrides {
		row[key] = value
	}
	return row
}

var alias = regexp.MustCompile(`^n(\d+)$`)

// byNumbers answers a GraphQL read of issues by number with issue(number) for each alias the query names, and
// a NOT_FOUND error for each it answers null when notFound is set.
func byNumbers(t *testing.T, c call, issue func(number int) any, notFound bool) answer {
	repository := map[string]any{}
	var errs []any
	for name, value := range c.variables(t) {
		if m := alias.FindStringSubmatch(name); m != nil {
			key := "i" + m[1]
			repository[key] = issue(int(value.(float64)))
			if repository[key] == nil && notFound {
				errs = append(errs, map[string]any{"type": "NOT_FOUND", "path": []any{"repository", key}, "message": "raw provider text"})
			}
		}
	}
	body := map[string]any{"data": map[string]any{"repository": repository}}
	if len(errs) > 0 {
		body["errors"] = errs
	}
	return ok(body)
}

func pairs(list []events.IncomingEvent, second func(events.IncomingEvent) string) [][2]string {
	out := [][2]string{}
	for _, event := range list {
		out = append(out, [2]string{event.ObjectID, second(event)})
	}
	return out
}

func state(event events.IncomingEvent) string { return text(event.Ticket.State) }

func TestReadsAnIssueNumberStateNormalizedLabelsAndCreationTimeWithoutAPriority(t *testing.T) {
	f := newFake(t, func(c call) answer { return ok([]any{ticketIssue(nil)}) })
	result, err := f.connector().Poll(background, f.connection(), credential, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	got := result.Events[0].Ticket
	if text(got.Identifier) != "#7" || text(got.State) != "open" || !slices.Equal(got.Labels, []string{"milo", "bug"}) ||
		got.Priority != nil || got.CreatedAt == nil || *got.CreatedAt != ms(at) {
		t.Fatalf("ticket %+v", got)
	}
}

func TestReadsAKnownIssueByItsNumberAndFindsAnUnknownOneAmongRecentIssues(t *testing.T) {
	f := newFake(t, func(c call) answer { return ok([]any{ticketIssue(nil)}) })
	connector, config := f.connector(), f.connection()
	if _, err := connector.Poll(background, config, credential, events.PollOptions{}); err != nil {
		t.Fatal(err)
	}
	f.reset()
	f.setRoute(func(c call) answer {
		if c.Path == "/graphql" {
			return byNumbers(t, c, func(number int) any {
				if number == 7 {
					return graphqlIssue(map[string]any{"state": "CLOSED", "labels": map[string]any{"nodes": []any{}}})
				}
				return nil
			}, false)
		}
		if strings.HasPrefix(c.Path, "/repos/team/repository/issues?state=all&sort=updated") {
			return ok([]any{ticketIssue(map[string]any{"id": 99, "number": 9, "state": "open"}), map[string]any{"id": 100, "pull_request": map[string]any{}}})
		}
		return unexpected(t, c)
	})
	got, err := connector.FetchIssues(background, config, credential, []string{"42", "99", "123"}, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if want := [][2]string{{"42", "closed"}, {"99", "open"}}; !slices.Equal(pairs(got, state), want) {
		t.Fatalf("events %v", pairs(got, state))
	}
	if want := []string{"/graphql", "/repos/team/repository/issues?state=all&sort=updated&direction=desc&per_page=100&page=1"}; !slices.Equal(f.paths(), want) {
		t.Fatalf("paths %v", f.paths())
	}
	// The read by number is a query that changes nothing, of the connection's repository only.
	first := f.requests()[0]
	variables := first.variables(t)
	if first.Method != http.MethodPost || variables["owner"] != "team" || variables["name"] != "repository" || variables["n0"] != float64(7) {
		t.Fatalf("read by number %s %v", first.Method, variables)
	}
	for _, c := range f.requests() {
		if c.Header.Get("authorization") != "Bearer provider-secret" {
			t.Fatalf("authorization %q", c.Header.Get("authorization"))
		}
	}
}

func TestReadsAnIssueThroughItsPersistedKeyAfterARestartOnlyWhenTheIDMatches(t *testing.T) {
	f := newFake(t, func(c call) answer {
		if c.Path == "/graphql" {
			return byNumbers(t, c, func(number int) any {
				if number == 7 {
					return graphqlIssue(map[string]any{"state": "CLOSED"})
				}
				// #8 now names another issue: it is not ticket 55, which is then looked for among recent issues.
				return graphqlIssue(map[string]any{"fullDatabaseId": "77", "number": 8})
			}, false)
		}
		if strings.HasPrefix(c.Path, "/repos/team/repository/issues?state=all&sort=updated") {
			return ok([]any{})
		}
		return unexpected(t, c)
	})
	// A new connector has seen no event: the key Milo persisted with the request is its only hint.
	connector, config := f.connector(), f.connection()
	got, err := connector.FetchIssues(background, config, credential, []string{"42", "55"}, map[string]string{"42": "#7", "55": "#8"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if want := [][2]string{{"42", "closed"}}; !slices.Equal(pairs(got, state), want) {
		t.Fatalf("events %v", pairs(got, state))
	}
	recent := "/repos/team/repository/issues?state=all&sort=updated&direction=desc&per_page=100&page=1"
	if want := []string{"/graphql", recent}; !slices.Equal(f.paths(), want) {
		t.Fatalf("paths %v", f.paths())
	}
	if variables := f.requests()[0].variables(t); variables["n0"] != float64(7) || variables["n1"] != float64(8) {
		t.Fatalf("variables %v", variables)
	}
	// A malformed key, or a number GitHub cannot name, is never turned into a path or a query.
	f.reset()
	if _, err := connector.FetchIssues(background, config, credential, []string{"56", "57"}, map[string]string{"56": "#8/../../x", "57": "#2147483648"}, nil); err != nil {
		t.Fatal(err)
	}
	if want := []string{recent}; !slices.Equal(f.paths(), want) {
		t.Fatalf("paths %v", f.paths())
	}
}

func TestReadsTheIssuesOfKnownNumbersInOneRequestHoweverManyTicketsItCovers(t *testing.T) {
	for _, tc := range []struct{ count, requests int }{{1, 1}, {10, 1}, {50, 1}, {120, 3}} {
		f := newFake(t, func(c call) answer {
			if c.Path != "/graphql" {
				return unexpected(t, c)
			}
			return byNumbers(t, c, func(number int) any {
				return graphqlIssue(map[string]any{"fullDatabaseId": strconv.Itoa(1000 + number), "number": number})
			}, false)
		})
		ids := []string{}
		hints := map[string]string{}
		want := [][2]string{}
		for number := 1; number <= tc.count; number++ {
			id := strconv.Itoa(1000 + number)
			ids = append(ids, id)
			hints[id] = "#" + strconv.Itoa(number)
			want = append(want, [2]string{id, "#" + strconv.Itoa(number)})
		}
		got, err := f.connector().FetchIssues(background, f.connection(), credential, ids, hints, nil)
		if err != nil {
			t.Fatal(err)
		}
		if !slices.Equal(pairs(got, func(e events.IncomingEvent) string { return text(e.Ticket.Identifier) }), want) {
			t.Fatalf("%d: events %v", tc.count, got)
		}
		if len(f.requests()) != tc.requests {
			t.Fatalf("%d tickets: %d requests", tc.count, len(f.requests()))
		}
	}
}

func TestFailsTheWholeReadOnAnAnswerOtherThanNotFoundNeverOnIssuesGitHubCannotFind(t *testing.T) {
	var current any
	f := newFake(t, func(c call) answer { return ok(current) })
	connector, config := f.connector(), f.connection()
	read := func() ([]events.IncomingEvent, error) {
		return connector.FetchIssues(background, config, credential, []string{"42", "43"}, map[string]string{"42": "#7", "43": "#8"}, nil)
	}
	notFound := func(path ...any) map[string]any {
		return map[string]any{"type": "NOT_FOUND", "path": path, "message": "raw provider text"}
	}
	// Issues GitHub cannot find are omitted; so is every issue of a repository it cannot find.
	current = map[string]any{"data": map[string]any{"repository": map[string]any{"i0": graphqlIssue(nil), "i1": nil}}, "errors": []any{notFound("repository", "i1")}}
	if got, err := read(); err != nil || len(got) != 1 || got[0].ObjectID != "42" {
		t.Fatalf("one missing: %v %v", got, err)
	}
	current = map[string]any{"data": map[string]any{"repository": nil}, "errors": []any{notFound("repository")}}
	if got, err := read(); err != nil || len(got) != 0 {
		t.Fatalf("repository missing: %v %v", got, err)
	}
	for _, invalid := range []any{
		map[string]any{"data": map[string]any{"repository": map[string]any{"i0": graphqlIssue(nil), "i1": nil}}, "errors": []any{map[string]any{"type": "RATE_LIMITED"}}},
		map[string]any{"data": map[string]any{"repository": map[string]any{"i0": graphqlIssue(nil), "i1": nil}}, "errors": []any{map[string]any{"type": "FORBIDDEN"}}},
		map[string]any{"errors": []any{map[string]any{"message": "raw provider text"}}},
		map[string]any{"data": nil},
		map[string]any{"data": map[string]any{"repository": map[string]any{"i0": graphqlIssue(nil)}}},
		map[string]any{"data": map[string]any{"repository": map[string]any{"i0": graphqlIssue(nil), "i1": graphqlIssue(map[string]any{"updatedAt": "never"})}}},
	} {
		current = invalid
		_, err := read()
		if code(t, err) != domain.ProviderUnavailable || strings.Contains(err.Error(), "raw provider text") {
			t.Fatalf("%s: %v", mustJSON(t, invalid), err)
		}
	}
}

func TestReturnsGitHubClosingAsTheStateItMovedTo(t *testing.T) {
	f := newFake(t, func(c call) answer {
		switch {
		case c.Path == "/user":
			return ok(map[string]any{"id": 1})
		case c.Method == http.MethodPost && strings.HasSuffix(c.Path, "/comments"):
			return ok(map[string]any{"id": 5})
		case c.Method == http.MethodGet && strings.Contains(c.Path, "/comments"):
			return ok([]any{})
		}
		return ok(nil)
	})
	connector, config := f.connector(), f.connection()
	url := "https://github.com/team/repository/issues/7"
	write := events.TicketWrite{ObjectID: "123", URL: &url, Body: "Milo marker", Marker: "marker", Stage: ptr(cstore.TicketStatusRecordStageDone)}
	got, err := connector.TicketWrite(background, config, events.Credential{Token: "t"}, write, nil)
	if err != nil || got.CommentID != "5" || !got.Transitioned || got.State.Value != "closed" || !got.State.Present {
		t.Fatalf("done: %+v %v", got, err)
	}
	// A progress label leaves the issue's state as it was.
	write.Stage = ptr(cstore.TicketStatusRecordStageStarted)
	got, err = connector.TicketWrite(background, config, events.Credential{Token: "t"}, write, nil)
	if err != nil || got.CommentID != "5" || !got.Transitioned || got.State.Present {
		t.Fatalf("started: %+v %v", got, err)
	}
}

// ticketMarker is the API's status comment marker (TICKET_MARKER of the tickets feature).
const ticketMarker = "Milo 상태 코멘트 · 자동 갱신"

func TestFindsItsOwnCommentAgainByTheMarkerUpdatesItAndLabelsTheStage(t *testing.T) {
	f := newFake(t, func(c call) answer {
		switch {
		case c.Path == "/user":
			return ok(map[string]any{"id": 1})
		case c.Path == "/repos/team/repository":
			return ok(map[string]any{"permissions": map[string]any{"push": true}})
		case c.Method == http.MethodGet && strings.HasPrefix(c.Path, "/repos/team/repository/issues/7/comments"):
			return ok([]any{
				map[string]any{"id": 5, "user": map[string]any{"id": 99}, "body": "someone else " + ticketMarker},
				map[string]any{"id": 6, "user": map[string]any{"id": 1}, "body": "old " + ticketMarker},
			})
		}
		return ok(map[string]any{})
	})
	connector, config := f.connector(), f.connection()
	credential := events.Credential{Token: "t"}
	access, err := connector.TicketAccess(background, config, credential)
	if err != nil || access.State != "confirmed" || access.Reason != nil {
		t.Fatalf("access %+v %v", access, err)
	}
	url := "https://github.com/team/repository/issues/7"
	body := "**Milo 진행 상황**\n- 단계: PR 리뷰 중\n\n" + ticketMarker
	write := events.TicketWrite{ObjectID: "701", URL: &url, Body: body, Marker: ticketMarker, Stage: ptr(cstore.TicketStatusRecordStageReview)}
	got, err := connector.TicketWrite(background, config, credential, write, nil)
	if err != nil || got.CommentID != "6" || !got.Transitioned || got.State.Present {
		t.Fatalf("write %+v %v", got, err)
	}
	var sent []string
	for _, c := range f.requests() {
		if !(c.Method == http.MethodGet && strings.Contains(c.Path, "/comments")) {
			sent = append(sent, c.Method+" "+c.Path)
		}
	}
	want := []string{
		"GET /repos/team/repository",
		"GET /user",
		"PATCH /repos/team/repository/issues/comments/6",
		"DELETE /repos/team/repository/issues/7/labels/milo%3A%20in%20progress",
		"POST /repos/team/repository/issues/7/labels",
	}
	if !slices.Equal(sent, want) {
		t.Fatalf("requests %v", sent)
	}
	calls := f.requests()
	if last := calls[len(calls)-1]; last.Body != `{"labels":["milo: in review"]}` {
		t.Fatalf("label body %s", last.Body)
	}
	// Done closes the issue as completed.
	f.reset()
	write.CommentID, write.Stage = ptr("6"), ptr(cstore.TicketStatusRecordStageDone)
	if _, err := connector.TicketWrite(background, config, credential, write, nil); err != nil {
		t.Fatal(err)
	}
	calls = f.requests()
	if last := calls[len(calls)-1]; last.Method != http.MethodPatch || last.Path != "/repos/team/repository/issues/7" ||
		last.Body != `{"state":"closed","state_reason":"completed"}` {
		t.Fatalf("done %+v", last)
	}
	// A body without the marker is refused before any write.
	f.reset()
	write.Body = "no marker"
	if _, err := connector.TicketWrite(background, config, credential, write, nil); code(t, err) != domain.InvalidInput || len(f.requests()) != 0 {
		t.Fatalf("no marker: %v, %d requests", err, len(f.requests()))
	}
}

func graphqlByNumber(id, number int, issueState, repository string) map[string]any {
	return map[string]any{
		"fullDatabaseId": strconv.Itoa(id), "number": number, "title": "Fix guide " + strconv.Itoa(number), "body": "Fix the spelling.",
		"state": issueState, "url": "https://github.com/" + repository + "/issues/" + strconv.Itoa(number), "createdAt": at, "updatedAt": later,
		"repository": map[string]any{"nameWithOwner": repository}, "labels": map[string]any{"nodes": []any{map[string]any{"name": "milo"}}},
	}
}

func TestOmitsAnIssueThatWasDeletedTransferredOrIsNotVisible(t *testing.T) {
	f := newFake(t, func(c call) answer {
		if c.Path != "/graphql" || c.Method != http.MethodPost {
			return unexpected(t, c)
		}
		return byNumbers(t, c, func(number int) any {
			switch number {
			case 8:
				return graphqlByNumber(44, 3, "OPEN", "elsewhere/repository")
			case 10:
				return graphqlByNumber(45, 10, "CLOSED", "team/repository")
			}
			return nil
		}, true)
	})
	got, err := f.connector().FetchIssues(background, f.connection(), events.Credential{Token: "event-token"},
		[]string{"42", "43", "44", "45"}, map[string]string{"42": "#7", "43": "#8", "44": "#9", "45": "#10"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if want := [][2]string{{"45", "closed"}}; !slices.Equal(pairs(got, state), want) {
		t.Fatalf("events %v", pairs(got, state))
	}
	// One query answers all four; the transferred issue's new place is never read.
	if want := []string{"/graphql"}; !slices.Equal(f.paths(), want) {
		t.Fatalf("paths %v", f.paths())
	}
}

func TestStillFailsTheWholeReadOnAFailedStatus(t *testing.T) {
	var elsewhere atomic.Int32
	evil := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { elsewhere.Add(1) }))
	t.Cleanup(evil.Close)
	for _, tc := range []struct {
		status int
		code   domain.Code
	}{{500, domain.ProviderUnavailable}, {429, domain.ProviderUnavailable}, {302, domain.ProviderUnavailable}, {401, domain.ProviderDenied}, {403, domain.ProviderDenied}} {
		f := newFake(t, func(c call) answer {
			if c.Path != "/graphql" {
				return unexpected(t, c)
			}
			if tc.status == 302 {
				return answer{status: 302, header: map[string]string{"location": evil.URL + "/x"}, raw: ptr("")}
			}
			return answer{status: tc.status, body: map[string]any{"message": "raw provider text"}}
		})
		_, err := f.connector().FetchIssues(background, f.connection(), events.Credential{Token: "event-token"},
			[]string{"42", "45"}, map[string]string{"42": "#7", "45": "#10"}, nil)
		if code(t, err) != tc.code {
			t.Fatalf("%d: %v", tc.status, err)
		}
	}
	if elsewhere.Load() != 0 {
		t.Fatal("a redirect was followed")
	}
}

func TestKeepsEveryOtherGitHubRequestOnFollowingNoRedirect(t *testing.T) {
	var elsewhere atomic.Int32
	moved := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { elsewhere.Add(1) }))
	t.Cleanup(moved.Close)
	f := newFake(t, func(c call) answer {
		if c.Path != "/repos/team/repository" {
			return unexpected(t, c)
		}
		return answer{status: 301, header: map[string]string{"location": moved.URL + "/repositories/9/issues/3"}, raw: ptr("")}
	})
	client := providerhttp.New([]string{f.origin()}, true)
	if _, err := client.Request(background, f.origin(), "/repos/team/repository", map[string]string{}, providerhttp.Options{}); code(t, err) != domain.ProviderUnavailable {
		t.Fatalf("got %v", err)
	}
	if elsewhere.Load() != 0 {
		t.Fatal("the redirect was followed")
	}
}
