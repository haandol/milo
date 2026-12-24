package jira

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

const (
	origin = "https://example.atlassian.net"
	at     = "2026-11-03T01:00:00.000Z"
	later  = "2026-11-04T01:00:00.000Z"
)

// request is one request that reached the fake Jira.
type request struct {
	Method        string
	Path          string // path and query as sent
	Body          any
	Authorization string
	// Raw is the body as sent, its key order kept.
	Raw []byte
}

// fakeJira answers each request with `answer`, recording it. A nil answer with no error writes `null`.
type fakeJira struct {
	mu       sync.Mutex
	requests []request
	answer   func(r request) (status int, body any)
}

func (f *fakeJira) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	data, _ := io.ReadAll(r.Body)
	var body any
	if len(data) > 0 {
		_ = json.Unmarshal(data, &body)
	}
	got := request{Method: r.Method, Path: r.URL.RequestURI(), Body: body, Authorization: r.Header.Get("Authorization"), Raw: data}
	f.mu.Lock()
	f.requests = append(f.requests, got)
	f.mu.Unlock()
	status, answer := f.answer(got)
	w.Header().Set("content-type", "application/json")
	w.WriteHeader(status)
	encoded, _ := json.Marshal(answer)
	_, _ = w.Write(encoded)
}

func (f *fakeJira) paths() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := []string{}
	for _, r := range f.requests {
		out = append(out, r.Path)
	}
	return out
}

type route struct{ target *url.URL }

func (r route) RoundTrip(req *http.Request) (*http.Response, error) {
	req.URL.Scheme, req.URL.Host = r.target.Scheme, r.target.Host
	return http.DefaultTransport.RoundTrip(req)
}

func serve(t *testing.T, answer func(r request) (int, any)) (*events.Connector, *fakeJira) {
	t.Helper()
	fake := &fakeJira{answer: answer}
	server := httptest.NewServer(fake)
	t.Cleanup(server.Close)
	target, _ := url.Parse(server.URL)
	client := providerhttp.New([]string{origin, "https://jira.example.com"}, false)
	client.Transport = route{target}
	connector, err := events.NewConnector(client, []events.AdapterFactory{New})
	if err != nil {
		t.Fatal(err)
	}
	return connector, fake
}

func connection(scope string) cstore.EventConnection {
	return cstore.EventConnection{
		ID: "event", ProjectID: "project", Revision: 1, OwnerID: "admin", Provider: cstore.EventProviderJira,
		Origin: origin, Scope: scope, CredentialID: "credential", Enabled: true,
		AllowedKinds: []string{"created", "updated", "closed", "alarm", "recovered"},
	}
}

var basic = events.Credential{Token: "jira-secret", Username: "fixture@example.test"}

func jql(t *testing.T, path string) string {
	t.Helper()
	u, err := url.Parse(path)
	if err != nil {
		t.Fatal(err)
	}
	return u.Query().Get("jql")
}

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func ptr[T any](v T) *T { return &v }

func jiraIssue(id string, priority any, overrides map[string]any) map[string]any {
	fields := map[string]any{
		"summary": "Order issue", "description": nil, "created": at, "updated": later,
		"status":   map[string]any{"name": "In Progress", "statusCategory": map[string]any{"key": "indeterminate"}},
		"labels":   []any{"Backend", "backend "},
		"priority": nil,
	}
	if priority != nil {
		fields["priority"] = map[string]any{"name": priority}
	}
	for k, v := range overrides {
		fields[k] = v
	}
	return map[string]any{"id": id, "key": "ORD-" + id, "fields": fields}
}

// event-connectors: extracts Jira document text and maps completed workflow state to closure.
func TestExtractsDocumentTextAndMapsCompletedStateToClosure(t *testing.T) {
	connector, fake := serve(t, func(request) (int, any) {
		return 200, map[string]any{"isLast": true, "issues": []any{map[string]any{
			"id": "123", "key": "ORD-1",
			"fields": map[string]any{
				"summary": "Order issue",
				"description": map[string]any{"type": "doc", "content": []any{map[string]any{
					"type": "paragraph", "content": []any{map[string]any{"type": "text", "text": "Expected behavior"}},
				}}},
				"created": at, "updated": at, "status": map[string]any{"statusCategory": map[string]any{"key": "done"}},
			},
		}}}
	})
	result, err := connector.Poll(context.Background(), connection("ORD"), basic, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	event := result.Events[0]
	if event.ObjectID != "123" || event.Body != "Expected behavior" || event.Kind != "closed" || event.URL == nil ||
		*event.URL != "https://example.atlassian.net/browse/ORD-1" {
		t.Fatalf("event %+v", event)
	}
	want := "Basic " + base64.StdEncoding.EncodeToString([]byte("fixture@example.test:jira-secret"))
	if fake.requests[0].Authorization != want {
		t.Fatalf("authorization %q", fake.requests[0].Authorization)
	}
}

// event-connectors: sweeps a Jira window in issue key order with its ends in the time zone of its user.
func TestSweepsAWindowInIssueKeyOrderInTheUsersTimeZone(t *testing.T) {
	row := func(number string) any {
		return map[string]any{"id": "100" + number, "key": "ORD-" + number, "fields": map[string]any{
			"summary": "Order issue", "description": nil, "created": at, "updated": at, "status": map[string]any{},
		}}
	}
	connector, fake := serve(t, func(r request) (int, any) {
		if r.Path == "/rest/api/3/myself" {
			return 200, map[string]any{"accountId": "me", "timeZone": "America/New_York"}
		}
		if strings.Contains(jql(t, r.Path), `key > "ORD-200"`) {
			return 200, map[string]any{"isLast": true, "issues": []any{row("201")}}
		}
		return 200, map[string]any{"isLast": false, "nextPageToken": "unused", "issues": []any{row("101"), row("200")}}
	})
	sweep := cstore.EventPollSweep{From: "2026-11-03T00:59:00.000Z", To: "2026-11-03T01:00:01.000Z", After: ptr("ORD-100")}
	config := connection("ORD")
	config.Cursor = ptr(at)
	config.PollSweep = cstore.Nullable[cstore.EventPollSweep]{Present: true, Value: sweep}
	first, err := connector.Poll(context.Background(), config, basic, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	next, _ := first.Sweep.Get()
	if *first.Cursor != at || !first.More || next.After == nil || *next.After != "ORD-200" {
		t.Fatalf("first %+v", first)
	}
	config.PollSweep = first.Sweep
	last, err := connector.Poll(context.Background(), config, basic, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	if *last.Cursor != sweep.To || !last.More || !last.Sweep.Null {
		t.Fatalf("last %+v", last)
	}
	var searches []string
	for _, path := range fake.paths() {
		if strings.HasPrefix(path, "/rest/api/3/search/jql") {
			searches = append(searches, jql(t, path))
			if u, _ := url.Parse(path); u.Query().Has("nextPageToken") {
				t.Fatalf("a page token was asked for: %s", path)
			}
		}
	}
	want := []string{
		`project = "ORD" AND updated >= "2026-11-02 19:59" AND updated < "2026-11-02 20:01" AND key > "ORD-100" ORDER BY key ASC`,
		`project = "ORD" AND updated >= "2026-11-02 19:59" AND updated < "2026-11-02 20:01" AND key > "ORD-200" ORDER BY key ASC`,
	}
	if !slices.Equal(searches, want) {
		t.Fatalf("searches %q", searches)
	}
}

// event-connectors (it.each): writes a Jira poll from a cursor as the wall-clock time of its New York user,
// asking /myself once.
func TestWritesAPollCursorAsTheUsersWallClockTime(t *testing.T) {
	for cursor, written := range map[string]string{
		// November 3: New York is five hours behind UTC.
		"2026-11-03T01:00:00.000Z": "2026-11-02 19:59",
		// Twenty minutes before New York sets its clocks back from 02:00 EDT: the wall-clock hour after recurs.
		"2026-11-01T05:40:00.000Z": "2026-10-31 22:39",
	} {
		t.Run(cursor, func(t *testing.T) {
			connector, fake := serve(t, func(r request) (int, any) {
				if r.Path == "/rest/api/3/myself" {
					return 200, map[string]any{"accountId": "me", "timeZone": "America/New_York"}
				}
				return 200, map[string]any{"isLast": true, "issues": []any{}}
			})
			config := connection("ORD")
			config.Cursor = ptr(cursor)
			result, err := connector.Poll(context.Background(), config, basic, events.PollOptions{})
			if err != nil || len(result.Events) != 0 || *result.Cursor != cursor || result.More {
				t.Fatalf("%+v %v", result, err)
			}
			if _, err := connector.Poll(context.Background(), config, basic, events.PollOptions{}); err != nil {
				t.Fatal(err)
			}
			myself, searches := 0, []string{}
			for _, path := range fake.paths() {
				if path == "/rest/api/3/myself" {
					myself++
				} else if strings.HasPrefix(path, "/rest/api/3/search/jql") {
					searches = append(searches, path)
				}
			}
			if myself != 1 || len(searches) != 2 {
				t.Fatalf("myself %d, searches %d", myself, len(searches))
			}
			if got := jql(t, searches[0]); got != `project = "ORD" AND updated >= "`+written+`" ORDER BY updated ASC` {
				t.Fatalf("jql %q", got)
			}
		})
	}
}

// event-connectors (it.each): fails a Jira poll from a cursor as the tracker being unavailable when /myself
// names no known time zone.
func TestFailsAPollWhenMyselfNamesNoKnownZone(t *testing.T) {
	for _, me := range []map[string]any{{"accountId": "me"}, {"accountId": "me", "timeZone": "Nowhere/City"}} {
		connector, fake := serve(t, func(r request) (int, any) {
			if r.Path == "/rest/api/3/myself" {
				return 200, me
			}
			return 200, map[string]any{"isLast": true, "issues": []any{}}
		})
		config := connection("ORD")
		config.Cursor = ptr(at)
		if _, err := connector.Poll(context.Background(), config, basic, events.PollOptions{}); code(err) != domain.ProviderUnavailable {
			t.Fatalf("%v: %v", me, err)
		}
		if !slices.Equal(fake.paths(), []string{"/rest/api/3/myself"}) {
			t.Fatalf("paths %v", fake.paths())
		}
	}
}

// ticket-connectors: maps Jira priorities by name and keeps the status as Jira spells it.
func TestMapsPrioritiesByNameAndKeepsTheStatusAsSpelled(t *testing.T) {
	connector, fake := serve(t, func(request) (int, any) {
		return 200, map[string]any{"isLast": true, "issues": []any{
			jiraIssue("1", "Highest", nil), jiraIssue("2", "High", nil), jiraIssue("3", "medium", nil),
			jiraIssue("4", "Low", nil), jiraIssue("5", "Lowest", nil), jiraIssue("6", "Blocker", nil), jiraIssue("7", nil, nil),
		}}
	})
	result, err := connector.Poll(context.Background(), connection("ORD"), basic, events.PollOptions{})
	if err != nil {
		t.Fatal(err)
	}
	var got []any
	for _, event := range result.Events {
		if event.Ticket.Priority == nil {
			got = append(got, nil)
		} else {
			got = append(got, *event.Ticket.Priority)
		}
	}
	if !reflect.DeepEqual(got, []any{1.0, 2.0, 3.0, 4.0, 5.0, nil, nil}) {
		t.Fatalf("priorities %v", got)
	}
	first := result.Events[0].Ticket
	if *first.Identifier != "ORD-1" || *first.State != "In Progress" || !slices.Equal(first.Labels, []string{"backend"}) ||
		*first.CreatedAt != 1793667600000 {
		t.Fatalf("ticket %+v", first)
	}
	if !strings.Contains(fake.requests[0].Path, "labels,priority") {
		t.Fatalf("path %s", fake.requests[0].Path)
	}
}

// ticket-connectors: reads Jira issues by id in bounded batches within the project scope.
func TestReadsIssuesByIDInBoundedBatchesWithinTheProject(t *testing.T) {
	connector, fake := serve(t, func(r request) (int, any) {
		query := jql(t, r.Path)
		inner := query[strings.Index(query, "id in (")+len("id in (") : strings.LastIndex(query, ")")]
		ids := strings.Split(inner, ",")
		return 200, map[string]any{"isLast": true, "issues": []any{jiraIssue(ids[0], "High", nil), jiraIssue(ids[1], "High", nil)}}
	})
	ids := []string{}
	for i := 1; i <= 120; i++ {
		ids = append(ids, itoa(i))
	}
	found, err := connector.FetchIssues(context.Background(), connection("ORD"), basic, ids, nil, nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(fake.requests) != 3 {
		t.Fatalf("%d requests", len(fake.requests))
	}
	if got := jql(t, fake.requests[0].Path); got != `project = "ORD" AND id in (`+strings.Join(ids[:50], ",")+`)` {
		t.Fatalf("jql %q", got)
	}
	if fake.requests[0].Authorization != "Basic "+base64.StdEncoding.EncodeToString([]byte("fixture@example.test:jira-secret")) {
		t.Fatalf("authorization %q", fake.requests[0].Authorization)
	}
	var got []string
	for _, event := range found {
		got = append(got, event.ObjectID)
	}
	if !slices.Equal(got, []string{"1", "2", "51", "52", "101", "102"}) {
		t.Fatalf("ids %v", got)
	}
	// An id that is not a Jira issue id is refused before anything is sent.
	before := len(fake.requests)
	if _, err := connector.FetchIssues(context.Background(), connection("ORD"), events.Credential{Token: "jira-secret"}, []string{"1) OR (project = OTHER"}, nil, nil); code(err) != domain.InvalidInput {
		t.Fatalf("got %v", err)
	}
	if len(fake.requests) != before {
		t.Fatal("a request was sent")
	}
}

func itoa(i int) string {
	b, _ := json.Marshal(i)
	return string(b)
}

// ticket-connectors: the Jira part of "returns the Jira and Linear state names and GitHub closing".
func TestReturnsTheStatusNameAWriteMovedTo(t *testing.T) {
	connector, _ := serve(t, func(r request) (int, any) {
		switch {
		case strings.HasSuffix(r.Path, "/comment?maxResults=100"):
			return 200, map[string]any{"comments": []any{}}
		case r.Path == "/rest/api/3/myself":
			return 200, map[string]any{"accountId": "me"}
		case strings.HasSuffix(r.Path, "/comment") && r.Method == "POST":
			return 200, map[string]any{"id": "10"}
		case strings.HasSuffix(r.Path, "/transitions") && r.Method == "GET":
			return 200, map[string]any{"transitions": []any{map[string]any{"id": "31", "to": map[string]any{"name": "In Review", "statusCategory": map[string]any{"key": "indeterminate"}}}}}
		}
		return 200, nil
	})
	stage := cstore.TicketStatusRecordStageReview
	outcome, err := connector.TicketWrite(context.Background(), connection("ORD"), events.Credential{Token: "t"},
		events.TicketWrite{ObjectID: "123", Body: "Milo marker", Marker: "marker", Stage: &stage}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if state, ok := outcome.State.Get(); outcome.CommentID != "10" || !outcome.Transitioned || !ok || state != "In Review" {
		t.Fatalf("outcome %+v", outcome)
	}
}

const marker = "<!-- milo-ticket-status -->"

var statusBody = "**Milo 진행 상황**\n- 단계: PR 리뷰 중\n\n" + marker

// ticket-write-back: transitions a Jira issue to the named status, or to the status category when no name
// is given.
func TestTransitionsToTheNamedStatusOrTheStatusCategory(t *testing.T) {
	connector, fake := serve(t, func(r request) (int, any) {
		switch {
		case r.Path == "/rest/api/3/myself":
			return 200, map[string]any{"accountId": "me"}
		case strings.HasSuffix(r.Path, "/comment?maxResults=100"):
			return 200, map[string]any{"comments": []any{}}
		case strings.HasSuffix(r.Path, "/comment") && r.Method == "POST":
			return 200, map[string]any{"id": "300"}
		case strings.HasSuffix(r.Path, "/transitions") && r.Method == "GET":
			return 200, map[string]any{"transitions": []any{
				map[string]any{"id": "11", "to": map[string]any{"name": "In Progress", "statusCategory": map[string]any{"key": "indeterminate"}}},
				map[string]any{"id": "21", "to": map[string]any{"name": "Code Review", "statusCategory": map[string]any{"key": "indeterminate"}}},
				map[string]any{"id": "31", "to": map[string]any{"name": "Done", "statusCategory": map[string]any{"key": "done"}}},
			}}
		}
		return 200, map[string]any{}
	})
	jira := connection("OPS")
	jira.Origin = "https://jira.example.com"
	write := func(commentID *string, stage cstore.TicketStatusRecordStage, states cstore.ProfileFactoryTrackerStates) events.TicketWrite {
		return events.TicketWrite{ObjectID: "10001", URL: ptr("https://github.com/team/repository/issues/7"), CommentID: commentID,
			Body: statusBody, Marker: marker, Stage: &stage, States: states}
	}
	result, err := connector.TicketWrite(context.Background(), jira, events.Credential{Token: "t"}, write(nil, cstore.TicketStatusRecordStageReview, cstore.ProfileFactoryTrackerStates{}), nil)
	if state, _ := result.State.Get(); err != nil || result.CommentID != "300" || !result.Transitioned || state != "Code Review" {
		t.Fatalf("%+v %v", result, err)
	}
	lastBody := func() any { return fake.requests[len(fake.requests)-1].Body }
	if last := fake.requests[len(fake.requests)-1]; last.Method != "POST" || !reflect.DeepEqual(last.Body, map[string]any{"transition": map[string]any{"id": "21"}}) {
		t.Fatalf("last %+v", last)
	}
	if _, err := connector.TicketWrite(context.Background(), jira, events.Credential{Token: "t"}, write(ptr("300"), cstore.TicketStatusRecordStageDone, cstore.ProfileFactoryTrackerStates{}), nil); err != nil {
		t.Fatal(err)
	}
	if !reflect.DeepEqual(lastBody(), map[string]any{"transition": map[string]any{"id": "31"}}) {
		t.Fatalf("done %v", lastBody())
	}
	// A named status that the workflow lacks leaves the comment only.
	named, err := connector.TicketWrite(context.Background(), jira, events.Credential{Token: "t"}, write(ptr("300"), cstore.TicketStatusRecordStageStarted, cstore.ProfileFactoryTrackerStates{Started: ptr("Doing")}), nil)
	if err != nil || named.Transitioned {
		t.Fatalf("%+v %v", named, err)
	}
}

// ticket-write-back: reads back a Jira issue already in the target status instead of reporting no transition.
func TestReadsBackAnIssueAlreadyInTheTargetStatus(t *testing.T) {
	var mu sync.Mutex
	status := map[string]any{"name": "In Review", "statusCategory": map[string]any{"key": "indeterminate"}}
	connector, fake := serve(t, func(r request) (int, any) {
		switch {
		case strings.HasSuffix(r.Path, "/comment/300"):
			return 200, map[string]any{"id": "300"}
		case strings.HasSuffix(r.Path, "/transitions") && r.Method == "GET":
			return 200, map[string]any{"transitions": []any{
				map[string]any{"id": "11", "to": map[string]any{"name": "In Progress", "statusCategory": map[string]any{"key": "indeterminate"}}},
				map[string]any{"id": "31", "to": map[string]any{"name": "Done", "statusCategory": map[string]any{"key": "done"}}},
			}}
		case r.Path == "/rest/api/3/issue/10001?fields=status":
			mu.Lock()
			defer mu.Unlock()
			return 200, map[string]any{"id": "10001", "fields": map[string]any{"status": status}}
		}
		return 500, nil
	})
	jira := connection("OPS")
	jira.Origin = "https://jira.example.com"
	stage := cstore.TicketStatusRecordStageReview
	review := func(states cstore.ProfileFactoryTrackerStates) events.TicketWriteOutcome {
		t.Helper()
		outcome, err := connector.TicketWrite(context.Background(), jira, events.Credential{Token: "t"}, events.TicketWrite{
			ObjectID: "10001", URL: ptr("https://github.com/team/repository/issues/7"), CommentID: ptr("300"), Body: statusBody,
			Marker: marker, Stage: &stage, States: states,
		}, nil)
		if err != nil {
			t.Fatal(err)
		}
		return outcome
	}
	moved := func(o events.TicketWriteOutcome, state string) bool {
		got, ok := o.State.Get()
		return o.CommentID == "300" && o.Transitioned && ok && got == state
	}
	// A retry after Milo's own transition was applied but its answer lost: the issue is already there.
	if o := review(cstore.ProfileFactoryTrackerStates{Review: ptr("in review")}); !moved(o, "In Review") {
		t.Fatalf("named %+v", o)
	}
	// Without a configured name, the status category and a review name decide, as they do for a transition.
	if o := review(cstore.ProfileFactoryTrackerStates{}); !moved(o, "In Review") {
		t.Fatalf("category %+v", o)
	}
	// An issue somewhere else is still left with the comment only.
	mu.Lock()
	status = map[string]any{"name": "Blocked", "statusCategory": map[string]any{"key": "indeterminate"}}
	mu.Unlock()
	for _, states := range []cstore.ProfileFactoryTrackerStates{{Review: ptr("In Review")}, {}} {
		if o := review(states); o.CommentID != "300" || o.Transitioned || o.State.Present {
			t.Fatalf("elsewhere %+v", o)
		}
	}
	for _, r := range fake.requests {
		if r.Method == "POST" {
			t.Fatalf("sent %s %s", r.Method, r.Path)
		}
	}
}

// ticket-provider-answers: omits a Jira issue the project search no longer returns.
func TestOmitsAnIssueTheProjectSearchNoLongerReturns(t *testing.T) {
	connector, fake := serve(t, func(r request) (int, any) {
		if !strings.HasPrefix(r.Path, "/rest/api/3/search/jql?") || jql(t, r.Path) != `project = "ORD" AND id in (10001,10002)` {
			t.Errorf("unexpected %s", r.Path)
		}
		return 200, map[string]any{"isLast": true, "issues": []any{map[string]any{"id": "10002", "key": "ORD-2", "fields": map[string]any{
			"summary": "Order issue", "description": nil, "created": at, "updated": later,
			"status": map[string]any{"name": "Done", "statusCategory": map[string]any{"key": "done"}}, "labels": []any{}, "priority": nil,
		}}}}
	})
	found, err := connector.FetchIssues(context.Background(), connection("ORD"), events.Credential{Token: "jira-token", Username: "fixture@example.test"}, []string{"10001", "10002"}, nil, nil)
	if err != nil || len(found) != 1 || found[0].ObjectID != "10002" || found[0].Kind != "closed" || len(fake.requests) != 1 {
		t.Fatalf("%+v %v %d", found, err, len(fake.requests))
	}
}
