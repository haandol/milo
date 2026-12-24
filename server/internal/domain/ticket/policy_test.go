package ticket

import (
	"os"
	"slices"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// testdata/javascript.json holds what the TypeScript rules answer for the same inputs (the recorded TypeScript
// behavior). It is read with jsjson, since encoding/json would replace its lone surrogate escapes.
func vectors(t *testing.T) *jsjson.Object {
	t.Helper()
	data, err := os.ReadFile("testdata/javascript.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(data)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func list(t *testing.T, object *jsjson.Object, key string) []any {
	t.Helper()
	value, ok := object.Get(key)
	if !ok {
		t.Fatalf("no %q in the vectors", key)
	}
	return value.([]any)
}

func ptr[T any](value T) *T { return &value }

var tracker = &Tracker{ActiveStates: []string{"Todo", " In Progress "}, TerminalStates: []string{"Done", "Cancelled"}}

// ticket-policy.test.ts: places a state as active, terminal or inactive, comparing without case or
// surrounding blanks.
func TestTicketActivityPlacesStates(t *testing.T) {
	for _, c := range []struct {
		state   *string
		tracker *Tracker
		want    Activity
	}{
		{ptr("in progress"), tracker, Active},
		{ptr("DONE"), tracker, Terminal},
		{ptr("Backlog"), tracker, Inactive},
		{nil, tracker, Inactive},
		// A state listed in both lists ends work.
		{ptr("Done"), &Tracker{ActiveStates: []string{"Done"}, TerminalStates: []string{"Done"}}, Terminal},
	} {
		if got := TicketActivity(c.state, c.tracker); got != c.want {
			t.Errorf("TicketActivity(%v) = %q, want %q", c.state, got, c.want)
		}
	}
}

// ticket-policy.test.ts: keeps every received ticket eligible when no active states are configured.
func TestTicketActivityWithoutActiveStatesIsUnrestricted(t *testing.T) {
	if got := TicketActivity(ptr("Backlog"), nil); got != Unrestricted {
		t.Errorf("no tracker: %q", got)
	}
	if got := TicketActivity(nil, &Tracker{}); got != Unrestricted {
		t.Errorf("no state: %q", got)
	}
	if got := TicketActivity(ptr("Done"), &Tracker{TerminalStates: []string{"done"}}); got != Terminal {
		t.Errorf("terminal: %q", got)
	}
}

// ticket-policy.test.ts: requires every label, and a blank required label matches nothing.
func TestRoutableRequiresEveryLabel(t *testing.T) {
	if !Routable([]string{"agent", "backend"}, &Tracker{RequiredLabels: []string{"Agent"}}) {
		t.Error("a carried label does not route")
	}
	if Routable([]string{"backend"}, &Tracker{RequiredLabels: []string{"agent"}}) {
		t.Error("a missing label routes")
	}
	if Routable([]string{"agent"}, &Tracker{RequiredLabels: []string{" "}}) {
		t.Error("a blank required label routes")
	}
	if !Routable([]string{}, nil) {
		t.Error("no tracker does not route")
	}
	if got := NormalizeLabels([]string{" Agent", "agent", "", "Backend "}); !slices.Equal(got, []string{"agent", "backend"}) {
		t.Errorf("NormalizeLabels = %q", got)
	}
}

// ticket-policy.test.ts: orders priority 1 to 4 first, then age, then identifier; work without a ticket has no
// priority.
func TestCompareWorkPriorityOrdersDispatch(t *testing.T) {
	snapshot := func(priority float64, createdAt *float64, identifier string) *cstore.TicketSnapshot {
		return &cstore.TicketSnapshot{Priority: &priority, CreatedAt: createdAt, Identifier: &identifier}
	}
	type work struct {
		id     string
		ticket *cstore.TicketSnapshot
	}
	items := []work{
		{"none", nil},
		{"p3-old", snapshot(3, ptr(1.0), "A-9")},
		{"p1-new", snapshot(1, ptr(50.0), "A-2")},
		{"p0", snapshot(0, ptr(0.0), "A-1")},
		{"p3-new", snapshot(3, ptr(10.0), "A-3")},
		{"p3-undated", snapshot(3, nil, "A-0")},
		{"p1-tie", snapshot(1, ptr(50.0), "A-1")},
	}
	slices.SortStableFunc(items, func(a, b work) int { return CompareWorkPriority(a.ticket, b.ticket) })
	var got []string
	for _, item := range items {
		got = append(got, item.id)
	}
	want := []string{"p1-tie", "p1-new", "p3-old", "p3-new", "p3-undated", "p0", "none"}
	if !slices.Equal(got, want) {
		t.Errorf("order = %q, want %q", got, want)
	}
}

// ticket-policy.test.ts: waits 10 s × 2^(n − 1) and never more than the cap.
func TestRetryDelayDoublesUpToTheCap(t *testing.T) {
	var got []float64
	for n := 1; n <= 7; n++ {
		got = append(got, RetryDelayMS(n, nil))
	}
	if want := []float64{10_000, 20_000, 40_000, 80_000, 160_000, 300_000, 300_000}; !slices.Equal(got, want) {
		t.Errorf("delays = %v", got)
	}
	if got := RetryDelayMS(3, ptr(30_000.0)); got != 30_000 {
		t.Errorf("capped = %v", got)
	}
	if got := RetryDelayMS(0, nil); got != 10_000 {
		t.Errorf("no failure = %v", got)
	}
	if got := RetryDelayMS(1000, nil); got != 300_000 {
		t.Errorf("many failures = %v", got)
	}
}

// Every code point lowercases as String#toLowerCase does, and names and labels normalize as the TypeScript does,
// final sigma and lone surrogates included.
func TestNamesNormalizeAsJavaScript(t *testing.T) {
	v := vectors(t)
	changed := map[rune]string{}
	for _, entry := range list(t, v, "lower") {
		pair := entry.([]any)
		changed[rune(pair[0].(float64))] = pair[1].(string)
	}
	for r := rune(0); r <= 0x10FFFF; r++ {
		if r >= 0xD800 && r <= 0xDFFF {
			continue
		}
		want, ok := changed[r]
		if !ok {
			want = string(r)
		}
		if got := js.ToLowerCase(string(r)); got != want {
			t.Errorf("lower(U+%04X) = %q, want %q", r, got, want)
		}
	}
	for _, entry := range list(t, v, "names") {
		pair := entry.([]any)
		if got := domain.NormalizeName(pair[0].(string)); got != pair[1].(string) {
			t.Errorf("NormalizeName(%q) = %q, want %q", pair[0], got, pair[1])
		}
	}
	for _, entry := range list(t, v, "labels") {
		pair := entry.([]any)
		got := NormalizeLabels(stringList(pair[0]))
		if want := stringList(pair[1]); !slices.Equal(got, want) {
			t.Errorf("NormalizeLabels(%q) = %q, want %q", pair[0], got, want)
		}
	}
}

// Every pair of tickets compares with the sign the TypeScript gives, identifiers by UTF-16 code units.
func TestCompareWorkPriorityAsJavaScript(t *testing.T) {
	v := vectors(t)
	var tickets []*cstore.TicketSnapshot
	for _, entry := range list(t, v, "tickets") {
		object, _ := entry.(*jsjson.Object)
		if object == nil {
			tickets = append(tickets, nil)
			continue
		}
		snapshot := &cstore.TicketSnapshot{}
		if value, ok := object.Number("priority"); ok {
			snapshot.Priority = &value
		}
		if value, ok := object.Number("createdAt"); ok {
			snapshot.CreatedAt = &value
		}
		if value, ok := object.String("identifier"); ok {
			snapshot.Identifier = &value
		}
		tickets = append(tickets, snapshot)
	}
	for _, entry := range list(t, v, "order") {
		triple := entry.([]any)
		i, j, want := int(triple[0].(float64)), int(triple[1].(float64)), int(triple[2].(float64))
		if got := CompareWorkPriority(tickets[i], tickets[j]); got != want {
			t.Errorf("CompareWorkPriority(%d, %d) = %d, want %d", i, j, got, want)
		}
	}
}

func stringList(value any) []string {
	out := []string{}
	for _, item := range value.([]any) {
		out = append(out, item.(string))
	}
	return out
}

// Milo's own write is its last confirmed state, or the target of a transition still being settled, compared
// trimmed and without case; a blank name and a person's state are not Milo's.
func TestWrittenByMilo(t *testing.T) {
	states := &TrackerStates{Started: ptr("In Progress")}
	confirmed := &cstore.TicketStatusRecord{WrittenState: cstore.Of("Review ")}
	settling := &cstore.TicketStatusRecord{
		WrittenState: cstore.Null[string](),
		Writing:      cstore.Of(cstore.TicketStatusRecordWriting{Stage: cstore.TicketStatusRecordStageStarted, Targets: []string{"Doing"}}),
	}
	for _, c := range []struct {
		state  *string
		status *cstore.TicketStatusRecord
		want   bool
	}{
		{ptr("review"), confirmed, true},
		{ptr("Todo"), confirmed, false},
		{nil, confirmed, false},
		{ptr("in progress"), settling, true},
		{ptr("DOING"), settling, true},
		{ptr("Todo"), settling, false},
		{ptr("review"), nil, false},
		{ptr(" "), &cstore.TicketStatusRecord{WrittenState: cstore.Of(" ")}, false},
	} {
		if got := WrittenByMilo(c.state, c.status, states); got != c.want {
			t.Errorf("WrittenByMilo(%v, %+v) = %v, want %v", c.state, c.status, got, c.want)
		}
	}
}
