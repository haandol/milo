package ticketsdomain

import (
	"encoding/json"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain/ticket"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript ticket rules answered (the recorded TypeScript behavior,
// testdata/typescript-tickets.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-tickets.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func items(t *testing.T, name string) []any {
	t.Helper()
	value, _ := recorded(t).Get(name)
	list, ok := value.([]any)
	if !ok {
		t.Fatalf("no recorded %s", name)
	}
	return list
}

// decode reads a recorded value into a Go value through its JSON.
func decode(t *testing.T, value any, out any) {
	t.Helper()
	if err := json.Unmarshal(jsjson.MustStringify(value), out); err != nil {
		t.Fatal(err)
	}
}

func field(item any, name string) any {
	value, _ := item.(*jsjson.Object).Get(name)
	return value
}

func TestTicketKeyIsTheDigestTypeScriptWrites(t *testing.T) {
	for _, item := range items(t, "keys") {
		connection, object := field(item, "connectionId").(string), field(item, "objectId").(string)
		if got := TicketKey(connection, object); got != field(item, "key") {
			t.Errorf("TicketKey(%q, %q) = %s, TypeScript %s", connection, object, got, field(item, "key"))
		}
	}
}

func TestTicketSnapshotNormalizesLabels(t *testing.T) {
	for _, item := range items(t, "tickets") {
		var metadata runtime.TicketMetadata
		decode(t, field(item, "ticket"), &metadata)
		got := TicketSnapshot(&metadata, field(item, "observedAt").(float64))
		var want cstore.TicketSnapshot
		decode(t, field(item, "snapshot"), &want)
		if !jsonEqual(t, got, &want) {
			t.Errorf("TicketSnapshot = %s, TypeScript %s", mustJSON(t, got), mustJSON(t, &want))
		}
	}
	if TicketSnapshot(nil, 1) != nil {
		t.Error("no metadata has a snapshot")
	}
}

func TestSameTicketComparesTheStateNotTheObservation(t *testing.T) {
	for _, item := range items(t, "same") {
		a, b := snapshotOf(t, field(item, "a")), snapshotOf(t, field(item, "b"))
		if got := SameTicket(a, b); got != field(item, "same") {
			t.Errorf("SameTicket(%s, %s) = %v", mustJSON(t, a), mustJSON(t, b), got)
		}
	}
}

func TestSelectsTicketsUnderActiveStatesOrRequiredLabels(t *testing.T) {
	for _, item := range items(t, "selects") {
		tracker := trackerOf(t, field(item, "tracker"))
		if got := SelectsTickets(tracker); got != field(item, "selects") {
			t.Errorf("SelectsTickets(%s) = %v", mustJSON(t, tracker), got)
		}
	}
}

// The cases of tests/ticket-policy.test.ts ("applies required labels without active states, and the state
// only under them"), then every recorded combination of tracker, state and labels.
func TestEligibleTicket(t *testing.T) {
	snapshot := func(state string, labels ...string) *cstore.TicketSnapshot {
		identifier := "ABC-7"
		return &cstore.TicketSnapshot{Identifier: &identifier, State: &state, Labels: labels, ObservedAt: 1}
	}
	labelsOnly := &ticket.Tracker{RequiredLabels: []string{"agent"}, TerminalStates: []string{"Done"}}
	both := &ticket.Tracker{
		ActiveStates: []string{"Todo", " In Progress "}, TerminalStates: []string{"Done", "Cancelled"},
		RequiredLabels: []string{"agent"},
	}
	cases := []struct {
		name    string
		ticket  *cstore.TicketSnapshot
		tracker *ticket.Tracker
		want    bool
	}{
		{"labels only, carried", snapshot("Backlog", "agent"), labelsOnly, true},
		{"labels only, missing", snapshot("Backlog", "bug"), labelsOnly, false},
		{"blank required label", snapshot("Todo", "agent"), &ticket.Tracker{RequiredLabels: []string{"agent", ""}}, false},
		{"active state and label", snapshot("Todo", "agent"), both, true},
		{"inactive state", snapshot("Backlog", "agent"), both, false},
		{"no ticket", nil, both, false},
	}
	for _, c := range cases {
		if got := EligibleTicket(c.ticket, c.tracker); got != c.want {
			t.Errorf("%s: EligibleTicket = %v, want %v", c.name, got, c.want)
		}
	}
	for _, item := range items(t, "eligible") {
		tracker, snapshot := trackerOf(t, field(item, "tracker")), snapshotOf(t, field(item, "ticket"))
		if got := EligibleTicket(snapshot, tracker); got != field(item, "eligible") {
			t.Errorf("EligibleTicket(%s, %s) = %v", mustJSON(t, snapshot), mustJSON(t, tracker), got)
		}
	}
}

func TestStateExcludesOnlyUnderActiveStates(t *testing.T) {
	active := &ticket.Tracker{ActiveStates: []string{"Todo"}}
	for _, activity := range []ticket.Activity{ticket.Unrestricted, ticket.Active, ticket.Terminal, ticket.Inactive} {
		if StateExcludes(activity, nil) || StateExcludes(activity, &ticket.Tracker{TerminalStates: []string{"Done"}}) {
			t.Errorf("%s excludes without active states", activity)
		}
		if got := StateExcludes(activity, active); got != (activity != ticket.Active) {
			t.Errorf("StateExcludes(%s) under active states = %v", activity, got)
		}
	}
}

func TestTicketGroupsByObjectInFirstOrder(t *testing.T) {
	groups, _ := recorded(t).Get("groups")
	var connection cstore.EventConnection
	decode(t, field(groups, "connection"), &connection)
	var requests []cstore.WorkRequest
	decode(t, field(groups, "requests"), &requests)
	var got []any
	for _, group := range TicketGroups(connection, requests) {
		ids := []any{}
		for _, request := range group.Requests {
			ids = append(ids, request.ID)
		}
		got = append(got, jsjson.Obj("objectId", group.ObjectID, "requests", ids))
	}
	if want := string(jsjson.MustStringify(field(groups, "groups"))); string(jsjson.MustStringify(got)) != want {
		t.Errorf("TicketGroups = %s, TypeScript %s", jsjson.MustStringify(got), want)
	}
}

type capabilities map[string]TrackerCapabilities

func (c capabilities) Capabilities(provider string) TrackerCapabilities { return c[provider] }

// tests/tracker-capabilities.test.ts: a tracker is polled by its declared capabilities, never by its name, and
// an unknown tracker is not.
func TestPolledTrackerFollowsDeclaredCapabilities(t *testing.T) {
	events := capabilities{
		"github":     {Intake: true, Poll: true},
		"jira":       {Intake: true, Poll: true},
		"cloudwatch": {Intake: true, Poll: false},
		"gitlab":     {Intake: false, Poll: true},
	}
	for provider, want := range map[string]bool{"github": true, "jira": true, "cloudwatch": false, "gitlab": false, "bitbucket": false} {
		if got := PolledTracker(events, provider); got != want {
			t.Errorf("PolledTracker(%s) = %v, want %v", provider, got, want)
		}
	}
}

func snapshotOf(t *testing.T, value any) *cstore.TicketSnapshot {
	if value == nil {
		return nil
	}
	var snapshot cstore.TicketSnapshot
	decode(t, value, &snapshot)
	return &snapshot
}

func trackerOf(t *testing.T, value any) *ticket.Tracker {
	if value == nil {
		return nil
	}
	var tracker ticket.Tracker
	decode(t, value, &tracker)
	return &tracker
}

func mustJSON(t *testing.T, value any) string {
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}

func jsonEqual(t *testing.T, a, b any) bool { return mustJSON(t, a) == mustJSON(t, b) }
