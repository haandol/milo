package ticketsroutes_test

import (
	"context"
	"slices"
	"sort"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fakeTrackers are the shipped trackers' connector, as FixtureEvents is: their declared capabilities and polls
// that find nothing.
type fakeTrackers struct {
	*events.Connector
	mu    sync.Mutex
	polls []string
}

func newTrackers(t *testing.T) *fakeTrackers {
	connector, err := trackers.NewConnector(providerhttp.New([]string{"https://api.github.com"}, false))
	if err != nil {
		t.Fatal(err)
	}
	return &fakeTrackers{Connector: connector}
}

func (e *fakeTrackers) Poll(_ context.Context, connection cstore.EventConnection, _ events.Credential, _ events.PollOptions) (*events.PollResult, error) {
	e.mu.Lock()
	defer e.mu.Unlock()
	e.polls = append(e.polls, string(connection.Provider))
	return &events.PollResult{Events: []events.IncomingEvent{}}, nil
}

func sorted(values []string) []string {
	out := slices.Clone(values)
	sort.Strings(out)
	return out
}

var providers = []string{"github", "jira", "linear", "cloudwatch"}

// connected is a project with one connection of each shipped tracker, made through the route.
func connected(t *testing.T, options routetest.Options) (*routetest.Fixture, string, map[string]string) {
	t.Helper()
	f := routetest.New(t, options)
	project := f.CreateProject("Test project", "team/repository")
	id, _ := project.String("id")
	connections := map[string]string{}
	for _, provider := range providers {
		created := f.Call("/projects/"+id+"/event-connections", "POST", jsjson.Obj("provider", provider,
			"origin", "https://api.github.com", "scope", "team/repository", "token", "event-token"), "").Expect(200, "").Object()
		connections[provider], _ = created.String("id")
		if owner, _ := created.String("ownerId"); owner != "admin" {
			t.Fatalf("connection %s", jsjson.MustStringify(created))
		}
	}
	return f, id, connections
}

// tracker-capabilities.test.ts "creates, polls, takes in, writes back and re-reads exactly the trackers it did by
// name": a requested poll reaches the port for every polled tracker and answers the count.
func TestRequestedPollsReachEveryShippedTracker(t *testing.T) {
	events := newTrackers(t)
	f, project, connections := connected(t, routetest.Options{Events: events})
	for _, provider := range providers {
		answer := f.Call("/projects/"+project+"/event-connections/"+connections[provider]+"/poll", "POST", jsjson.Obj(), "").
			Expect(200, "")
		if string(answer.Body) != `{"count":0}` {
			t.Fatalf("poll answer %s", answer.Body)
		}
	}
	if got := sorted(events.polls); !slices.Equal(got, []string{"cloudwatch", "github", "jira", "linear"}) {
		t.Fatalf("polled %v", got)
	}
}

// tracker-capabilities.test.ts "defers a requested poll for every tracker": with long work deferred, every
// requested poll answers its control job.
func TestRequestedPollsAreDeferredForEveryTracker(t *testing.T) {
	events := newTrackers(t)
	f, project, connections := connected(t, routetest.Options{Events: events, LongWork: true})
	for _, provider := range providers {
		answer := f.Call("/projects/"+project+"/event-connections/"+connections[provider]+"/poll", "POST", jsjson.Obj(), "")
		if answer.Status >= 300 {
			t.Fatalf("poll of %s answered %d %s", provider, answer.Status, answer.Body)
		}
		if deferred, _ := answer.Object().Get("deferred"); deferred != true {
			t.Fatalf("poll answer %s", answer.Body)
		}
	}
	var targets []string
	for _, job := range list(t, f, "controlJobs") {
		if action, _ := job.String("action"); action == "events_poll" {
			target, _ := job.String("targetId")
			targets = append(targets, target)
		}
	}
	var want []string
	for _, provider := range providers {
		want = append(want, connections[provider])
	}
	if !slices.Equal(sorted(targets), sorted(want)) {
		t.Fatalf("deferred polls %v, want %v", targets, want)
	}
	if len(events.polls) != 0 {
		t.Fatalf("a deferred poll reached the tracker: %v", events.polls)
	}
}

// project-isolation-routes.test.ts: a poll or a write-back names a connection of the project in its path; another
// project's connection is not found and stays as it was, a person who is no administrator is refused, and none
// reaches the tracker.
func TestPollsStayInTheirProject(t *testing.T) {
	events := newTrackers(t)
	f, project, connections := connected(t, routetest.Options{Events: events})
	other := f.CreateProject("Other project", "team/other")
	otherID, _ := other.String("id")
	before := f.DB.Rows("SELECT kind,id,revision,body FROM documents WHERE project_id=$1 ORDER BY kind,id", project)
	f.Call("/projects/"+otherID+"/event-connections/"+connections["github"]+"/poll", "POST", jsjson.Obj(), "").Expect(404, "not_found")
	revision, _ := f.Record("eventConnections", connections["github"]).Number("revision")
	f.Call("/projects/"+otherID+"/event-connections/"+connections["github"]+"/write-back", "POST",
		jsjson.Obj("enabled", false, "revision", revision), "").Expect(404, "not_found")
	if f.DB.Rows("SELECT kind,id,revision,body FROM documents WHERE project_id=$1 ORDER BY kind,id", project) != before {
		t.Fatal("a call through another project's path changed the connection's project")
	}
	f.AddUser("stranger")
	f.Call("/projects/"+project+"/event-connections/"+connections["github"]+"/poll", "POST", jsjson.Obj(), "test-stranger-token").
		Expect(403, "forbidden")
	if len(events.polls) != 0 {
		t.Fatalf("a refused poll reached the tracker: %v", events.polls)
	}
}

// ticket-write-back.test.ts: write-back is turned off or on with a boolean at the connection's revision, the
// input read before the actor; a refused input changes nothing.
func TestWriteBackInputIsCheckedBeforeTheActor(t *testing.T) {
	f, project, connections := connected(t, routetest.Options{Events: newTrackers(t)})
	path := "/projects/" + project + "/event-connections/" + connections["github"] + "/write-back"
	before := f.Everything()
	for _, body := range []any{
		jsjson.Obj("enabled", "false", "revision", 1),
		jsjson.Obj("enabled", false, "revision", 0),
		jsjson.Obj("enabled", false),
		jsjson.Obj("enabled", false, "revision", 1, "extra", 1),
		nil,
	} {
		request := routetest.Request(path, "POST", body, "")
		delete(request.Header, "authorization")
		f.Serve(request).Expect(400, "invalid_input")
	}
	if f.Everything() != before {
		t.Fatal("a refused write-back change wrote")
	}
	revision, _ := f.Record("eventConnections", connections["github"]).Number("revision")
	changed := f.Call(path, "POST", jsjson.Obj("revision", revision, "enabled", false), "").Expect(200, "").Object()
	if next, _ := changed.Number("revision"); next != revision+1 {
		t.Fatalf("connection %s", jsjson.MustStringify(changed))
	}
	f.Call(path, "POST", jsjson.Obj("revision", revision, "enabled", true), "").Expect(409, "conflict")
}

// Milo receives no webhook deliveries (requests/intake, 2026-12-08): a delivery to the route that took them, signed
// or not, for any connection, is not found; one naming a foreign origin meets the Origin rule like any other
// write. Either way nothing is taken in, no record changes and no tracker is asked.
func TestWebhookDeliveriesAreNotServed(t *testing.T) {
	events := newTrackers(t)
	f, _, connections := connected(t, routetest.Options{Events: events})
	before := f.Everything()
	body := routetest.Text(`{"action":"opened","repository":{"full_name":"team/repository"},"issue":{"id":42,"title":"Fix"}}`)
	for _, provider := range providers {
		for _, origin := range []string{"", "https://evil.example"} {
			request := routetest.Request("/hooks/"+connections[provider], "POST", body, "")
			delete(request.Header, "authorization")
			request.Header["x-github-event"] = "issues"
			request.Header["x-hub-signature-256"] = "sha256=0000000000000000000000000000000000000000000000000000000000000000"
			request.Header["linear-signature"] = "0000000000000000000000000000000000000000000000000000000000000000"
			if origin == "" {
				f.Serve(request).Expect(404, "")
				continue
			}
			request.Header["origin"] = origin
			f.Serve(request).Expect(403, "forbidden")
		}
	}
	if f.Everything() != before {
		t.Fatal("a webhook delivery changed the store")
	}
	if len(events.polls) != 0 {
		t.Fatalf("a webhook delivery reached the tracker: %v", events.polls)
	}
}

// A new connection takes no webhook secret: one that names it is invalid_input and nothing of it, its credential
// included, is stored.
func TestConnectionsTakeNoWebhookSecret(t *testing.T) {
	f := routetest.New(t, routetest.Options{Events: newTrackers(t)})
	project := f.CreateProject("Test project", "team/repository")
	id, _ := project.String("id")
	before := f.Everything()
	f.Call("/projects/"+id+"/event-connections", "POST", jsjson.Obj("provider", "github", "origin", "https://api.github.com",
		"scope", "team/repository", "token", "event-token", "webhookSecret", "signed-fixture-secret"), "").Expect(400, "invalid_input")
	if f.Everything() != before {
		t.Fatal("a refused connection was stored")
	}
}
