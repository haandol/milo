package ticketshandler

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"math"
	"os"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// reconciliationFixture is testdata/typescript-reconciliation.json.gz: the calls the TypeScript tests made on the
// ticket reconciliation, each with the records it started from and ended with, the clock, the tracker's answers,
// the runs it interrupted and resumed, its log entries, what it learned in memory, and what it answered: the
// recorded TypeScript behavior.
type reconciliationFixture struct {
	services
	Cases []reconciliationCase `json:"cases"`
}

type reconciliationCase struct {
	serviceCase
	Logs  []json.RawMessage `json:"logs"`
	State json.RawMessage   `json:"state"`
}

var loadedReconciliation = sync.OnceValues(func() (*reconciliationFixture, error) {
	file, err := os.Open("testdata/typescript-reconciliation.json.gz")
	if err != nil {
		return nil, err
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		return nil, err
	}
	data, err := io.ReadAll(reader)
	if err != nil {
		return nil, err
	}
	var f reconciliationFixture
	return &f, json.Unmarshal(data, &f)
})

// rereads answers the tracker port's ticket reads as the TypeScript tracker answered the recorded call. Reads of
// different connections run side by side, so each read takes the first recorded one of its connection; every
// other operation is one the TypeScript call did not make.
type rereads struct {
	t        *testing.T
	declared map[string]events.Capabilities
	mu       sync.Mutex
	calls    []trackerCall
	used     []bool
	now      *atomic.Int64
	mismatch []string
}

func (r *rereads) Capabilities(provider string) events.Capabilities { return r.declared[provider] }

func (r *rereads) extra(operation string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.mismatch = append(r.mismatch, "an extra "+operation)
	return domain.NewError(domain.InternalError)
}

func (r *rereads) FetchIssues(_ context.Context, connection cstore.EventConnection, credential events.Credential, ids []string,
	identifiers map[string]string, timeoutMS *float64) ([]events.IncomingEvent, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	index := -1
	for i, call := range r.calls {
		if !r.used[i] && call.Connection.ID == connection.ID {
			index = i
			break
		}
	}
	if index < 0 {
		r.mismatch = append(r.mismatch, "a ticket read of "+connection.ID+" the TypeScript call did not make")
		return nil, domain.NewError(domain.InternalError)
	}
	r.used[index] = true
	call := r.calls[index]
	if call.Operation != "fetchIssues" || connection.Revision != call.Connection.Revision {
		r.mismatch = append(r.mismatch, fmt.Sprintf("fetchIssues of %s@%v where TypeScript called %s@%v", connection.ID,
			connection.Revision, call.Operation, call.Connection.Revision))
	}
	given := jsjson.NewObject()
	for _, id := range ids {
		if value, ok := identifiers[id]; ok {
			given.Set(id, value)
		}
	}
	list := make([]any, len(ids))
	for i, id := range ids {
		list[i] = id
	}
	var timeout any
	if timeoutMS != nil {
		timeout = jsjson.Obj("timeoutMs", *timeoutMS)
	}
	if got, want := canonical([]any{list, given, timeout}), canonical(jsValue(r.t, call.Input)); got != want {
		r.mismatch = append(r.mismatch, "fetchIssues input\n got "+got+"\nwant "+want)
	}
	credentialObject := jsjson.Obj("token", credential.Token)
	if credential.Username != "" {
		credentialObject.Set("username", credential.Username)
	}
	// Contract change (requests/intake, 2026-12-08: webhooks removed): a connection's stored webhook secret is no
	// longer given to its tracker, so the recorded credential is compared without it.
	recorded := jsValue(r.t, call.Credential)
	if object, ok := recorded.(*jsjson.Object); ok {
		object.Delete("webhookSecret")
	}
	if got, want := canonical(credentialObject), canonical(recorded); got != want {
		r.mismatch = append(r.mismatch, "fetchIssues credential "+got+", want "+want)
	}
	r.now.Store(int64(call.Now))
	if call.Failure != nil {
		if *call.Failure == "thrown" {
			return nil, fmt.Errorf("a tracker failure")
		}
		return nil, domain.NewError(domain.Code(*call.Failure))
	}
	read := []events.IncomingEvent{}
	for _, item := range jsValue(r.t, call.Answer).([]any) {
		event, ok := eventOf(item)
		if !ok {
			r.t.Fatalf("recorded event %s", jsjson.MustStringify(item))
		}
		read = append(read, event)
	}
	return read, nil
}

func (r *rereads) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, r.extra("poll")
}

func (r *rereads) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, r.extra("ticketAccess")
}

func (r *rereads) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, r.extra("ticketWrite")
}

func (r *rereads) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, r.extra("ticketReview")
}

// recordedRuns is the runs feature as the reconciliation calls it: each interrupt and resume is noted, and does
// nothing, as the TypeScript test's calls were hooks whose writes are not the call's own.
type recordedRuns struct {
	mu    sync.Mutex
	calls []string
}

func (r *recordedRuns) Interrupt(_ context.Context, id string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, "interrupt "+id)
	return nil
}

func (r *recordedRuns) ResumeHeld(_ context.Context, id string) (json.RawMessage, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, "resumeHeld "+id)
	return nil, nil
}

// reconciliationWorld is a context over the store whose clock stands at the call's time, whose tracker port
// answers ticket reads as the TypeScript tracker did and whose operational log is kept.
type reconciliationWorld struct {
	ctx     *platform.Context
	tracker *rereads
	runs    *recordedRuns
	now     *atomic.Int64
	mu      sync.Mutex
	logs    []string
}

func newReconciliationWorld(t *testing.T, c reconciliationCase, s platform.StateStore) *reconciliationWorld {
	t.Helper()
	w := &reconciliationWorld{runs: &recordedRuns{}, now: &atomic.Int64{}}
	w.now.Store(int64(c.Now))
	w.tracker = &rereads{t: t, declared: map[string]events.Capabilities{}, calls: c.Tracker, used: make([]bool, len(c.Tracker)), now: w.now}
	for provider, raw := range c.Capabilities {
		declared := capabilitiesOf(t, raw)
		// A TypeScript port that writes no ticket review marks makes Milo's label no signal; the Go port always
		// writes them, so its capabilities say so instead.
		if slices.Contains(c.Absent, "ticketWrite") || slices.Contains(c.Absent, "ticketReview") {
			declared.TicketReviewSection = false
		}
		w.tracker.declared[provider] = declared
	}
	ctx, err := platform.NewContext(platform.Dependencies{Store: s, Events: w.tracker, Origins: c.Origins,
		Now: func() int64 { return w.now.Load() },
		OperationsLog: func(entry platform.OperationsLogEntry) {
			w.mu.Lock()
			defer w.mu.Unlock()
			w.logs = append(w.logs, string(jsjson.MustStringify(entry.Object())))
		}})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = ctx
	return w
}

// readOf is a recorded read as the reconciliation applies it.
func readOf(t *testing.T, value any) *TicketRead {
	t.Helper()
	object := value.(*jsjson.Object)
	connection, _ := object.Get("connection")
	decoded, err := decode[cstore.EventConnection]("eventConnections", jsjson.MustStringify(connection))
	if err != nil {
		t.Fatal(err)
	}
	read := &TicketRead{Connection: decoded, IDs: []string{}, Events: []events.IncomingEvent{}}
	ids, _ := object.Get("ids")
	for _, id := range ids.([]any) {
		read.IDs = append(read.IDs, id.(string))
	}
	list, _ := object.Get("events")
	for _, item := range list.([]any) {
		event, ok := eventOf(item)
		if !ok {
			t.Fatalf("recorded event %s", jsjson.MustStringify(item))
		}
		read.Events = append(read.Events, event)
	}
	startedAt, _ := object.Number("startedAt")
	read.StartedAt = int64(startedAt)
	return read
}

// readObject is a read as the TypeScript reconciliation answers it, its connection by id and revision.
func readObject(read *TicketRead) any {
	if read == nil {
		return nil
	}
	list := make([]any, len(read.Events))
	for i, event := range read.Events {
		list[i] = eventObject(event)
	}
	ids := make([]any, len(read.IDs))
	for i, id := range read.IDs {
		ids[i] = id
	}
	return jsjson.Obj("connection", jsjson.Obj("id", read.Connection.ID, "revision", read.Connection.Revision), "ids", ids,
		"events", list, "startedAt", read.StartedAt)
}

func stringsOf(value any) []any {
	list, _ := value.([]any)
	return list
}

// TestReconciliationAsTypeScript makes every call testdata/typescript-reconciliation.json.gz recorded on the Go
// reconciliation, on a store holding the records the TypeScript call started from, and compares its answer or
// failure, every record afterwards (its JSON, keys in order), the audit entries, the ticket reads with their
// inputs, the runs it interrupted and resumed, its log entries and what it learned in memory. Each TypeScript
// test's calls run in its order on a store of its own.
func TestReconciliationAsTypeScript(t *testing.T) {
	f, err := loadedReconciliation()
	if err != nil {
		t.Fatal(err)
	}
	var order []string
	groups := map[string][]reconciliationCase{}
	for _, c := range f.Cases {
		if _, ok := groups[c.Test]; !ok {
			order = append(order, c.Test)
		}
		groups[c.Test] = append(groups[c.Test], c)
	}
	for _, name := range order {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			db := apitest.NewDatabase(t)
			s := db.Store()
			pool := db.Pool(2)
			t.Cleanup(pool.Close)
			for index, c := range groups[name] {
				t.Run(fmt.Sprintf("%d %s", index, c.Call), func(t *testing.T) { replayReconciliation(t, f, c, s, pool) })
			}
		})
	}
}

// recordedBounds are the polling interval's bounds and default the TypeScript runs were recorded under; the
// contract change that raised the lower bound and the default to 60 seconds (docs/adr/projects/profile/0001-
// profile.md) came later, and an interval a definition applied under them is read within the new ones.
var recordedBounds = domain.Bounds{Default: 30_000, Min: 10_000, Max: 600_000}

// recordedIntervalShift is how much earlier a recorded last read of the connection is given to the Go
// reconciliation: by how much its project's interval grew with the new bounds, so a connection the recorded call
// found due (or not yet due) is due (or not yet due) under them too.
func recordedIntervalShift(t *testing.T, c *platform.Context, connectionID string) int64 {
	t.Helper()
	connection, err := getValue[cstore.EventConnection](t.Context(), c.Store, "eventConnections", connectionID)
	if err != nil || connection == nil {
		return 0
	}
	record, err := getValue[cstore.FactoryDefinitionRecord](t.Context(), c.Store, "factoryDefinitions",
		profilehandler.FactoryDefinitionRecordID(connection.ProjectID))
	if err != nil {
		t.Fatal(err)
	}
	recorded := float64(recordedBounds.Default)
	if record != nil {
		if operations, ok := record.Operations.Get(); ok && operations.PollIntervalMS != nil {
			recorded = math.Max(float64(recordedBounds.Min), math.Min(*operations.PollIntervalMS, float64(recordedBounds.Max)))
		}
	}
	now, err := projectshandler.ProjectOperations(t.Context(), c, connection.ProjectID)
	if err != nil {
		t.Fatal(err)
	}
	return int64(now.PollIntervalMS - recorded)
}

// replayReconciliation makes one recorded call on the Go reconciliation and compares it with the TypeScript call.
func replayReconciliation(t *testing.T, f *reconciliationFixture, c reconciliationCase, s *store.Store, pool *pgxpool.Pool) {
	if strings.HasPrefix(c.Test, "tracker-adapters.test.ts > a tracker added only in the connectors package") {
		// The tracker contract the Go store validates names only the shipped trackers; a tracker a test adds to the
		// TypeScript connectors alone has no connection record the Go store takes.
		t.Skip("a tracker outside the shipped trackers")
	}
	reset(t, &f.services, c.serviceCase, s, pool)
	w := newReconciliationWorld(t, c, s)
	service := NewTicketReconciliation(w.ctx, w.runs)
	args := jsValue(t, c.Args).(*jsjson.Object)
	str := func(key string) string { value, _ := args.String(key); return value }
	state := jsjson.NewObject()
	if len(c.State) > 0 {
		state = jsValue(t, c.State).(*jsjson.Object)
	}
	// Calls made side by side are compared as sets.
	unordered := false
	var result any
	var failure error
	switch c.Call {
	case "reconcileAll":
		unordered = true
		given, _ := args.Object("refreshed")
		shifted := map[string]int64{}
		for _, id := range given.Keys() {
			at, _ := given.Number(id)
			shifted[id] = int64(at) - recordedIntervalShift(t, w.ctx, id)
			service.refreshed[id] = shifted[id]
		}
		failure = service.ReconcileAll(t.Context())
		// A connection the call did not read again keeps its last read, as given here.
		if want, ok := state.Object("refreshed"); ok {
			want = want.Clone()
			for id, at := range shifted {
				if recordedAt, ok := given.Number(id); ok {
					if wantAt, ok := want.Number(id); ok && wantAt == recordedAt {
						want.Set(id, float64(at))
					}
				}
			}
			state.Set("refreshed", want)
		}
		got := jsjson.NewObject()
		for _, id := range slices.Sorted(func(yield func(string) bool) {
			for id := range service.refreshed {
				if !yield(id) {
					return
				}
			}
		}) {
			got.Set(id, float64(service.refreshed[id]))
		}
		want, _ := state.Get("refreshed")
		if canonical(got) != canonical(want) {
			t.Errorf("refreshed %s, want %s", canonical(got), canonical(want))
		}
	case "beforeStart":
		unordered = true
		var starting []*cstore.RunsClass
		list, _ := args.Get("starting")
		for _, item := range list.([]any) {
			run, err := decode[cstore.RunsClass]("runs", jsjson.MustStringify(item))
			if err != nil {
				t.Fatal(err)
			}
			starting = append(starting, run)
		}
		var failed map[string]bool
		failed, failure = service.BeforeStart(t.Context(), starting)
		ids := []any{}
		for _, id := range slices.Sorted(func(yield func(string) bool) {
			for id := range failed {
				if !yield(id) {
					return
				}
			}
		}) {
			ids = append(ids, id)
		}
		result = ids
		recorded := stringsOf(jsValue(t, c.Result))
		slices.SortFunc(recorded, func(a, b any) int { return strings.Compare(a.(string), b.(string)) })
		c.Result = jsjson.MustStringify(recorded)
	case "reread":
		var count int
		count, failure = service.Reconcile(t.Context(), str("connectionId"))
		result = float64(count)
	case "read":
		selections := stringsOf(at(state, "selections"))
		chosen := 0
		pick := func(pending Pending) []string {
			if chosen >= len(selections) {
				t.Errorf("a selection the TypeScript read did not make")
				return nil
			}
			recorded := selections[chosen].(*jsjson.Object)
			chosen++
			ids := make([]any, len(pending.IDs))
			for i, id := range pending.IDs {
				ids[i] = id
			}
			identifiers := jsjson.NewObject()
			for id, identifier := range pending.Identifiers {
				identifiers.Set(id, identifier)
			}
			if got, want := canonical(jsjson.Obj("ids", ids, "identifiers", identifiers)), canonical(at(recorded, "pending")); got != want {
				t.Errorf("pending\n got %s\nwant %s", got, want)
			}
			var picked []string
			for _, id := range stringsOf(at(recorded, "ids")) {
				picked = append(picked, id.(string))
			}
			return picked
		}
		until, _ := args.Number("until")
		sent := 0
		var sending func()
		if given, _ := args.Get("sending"); given == true {
			sending = func() { sent++ }
		}
		var read *TicketRead
		read, failure = service.Read(t.Context(), str("connectionId"), pick, int64(until), sending)
		result = readObject(read)
		recorded := jsValue(t, c.Result)
		if object, ok := recorded.(*jsjson.Object); ok {
			connection, _ := object.Object("connection")
			id, _ := connection.String("id")
			revision, _ := connection.Number("revision")
			recorded = object.Clone().Set("connection", jsjson.Obj("id", id, "revision", revision))
		}
		c.Result = jsjson.MustStringify(recorded)
		if want, _ := state.Number("sent"); float64(sent) != want || chosen != len(selections) {
			t.Errorf("sent %d, want %v; %d selections of %d", sent, want, chosen, len(selections))
		}
	case "applyRead":
		value, _ := args.Get("read")
		var applied AppliedRead
		applied, failure = service.ApplyRead(t.Context(), readOf(t, value))
		settled := make([]any, len(applied.Settled))
		for i, id := range applied.Settled {
			settled[i] = id
		}
		result = jsjson.Obj("count", float64(applied.Count), "settled", settled, "changed", applied.Changed)
	case "ticketOf":
		value, _ := args.Get("run")
		run, err := decode[cstore.RunsClass]("runs", jsjson.MustStringify(value))
		if err != nil {
			t.Fatal(err)
		}
		var ref *TicketRef
		ref, failure = service.TicketOf(t.Context(), run)
		if ref != nil {
			result = jsjson.Obj("connectionId", ref.ConnectionID, "objectId", ref.ObjectID)
		}
	default:
		t.Fatalf("unknown call %s", c.Call)
	}
	if c.Failure != nil {
		if failure == nil || codeOf(failure) != domain.Code(*c.Failure) && *c.Failure != "thrown" {
			t.Fatalf("failure = %v, want %s", failure, *c.Failure)
		}
	} else if failure != nil {
		t.Fatalf("failure = %v (%s), want none", failure, codeOf(failure))
	}
	if len(w.tracker.mismatch) > 0 {
		t.Errorf("tracker calls:\n%s", strings.Join(w.tracker.mismatch, "\n"))
	}
	if made := len(slices.DeleteFunc(slices.Clone(w.tracker.used), func(used bool) bool { return !used })); made != len(c.Tracker) {
		t.Errorf("tracker calls: %d made, TypeScript made %d", made, len(c.Tracker))
	}
	var wantHooks []string
	for _, hook := range c.Hooks {
		wantHooks = append(wantHooks, hook.Hook+" "+strings.Join(hook.Args, " "))
	}
	hooks := w.runs.calls
	// Logged entries and hooks of reads made side by side keep no order between connections.
	logs, wantLogs := slices.Clone(w.logs), []string{}
	for _, raw := range c.Logs {
		wantLogs = append(wantLogs, string(jsjson.MustStringify(jsValue(t, raw))))
	}
	if unordered {
		slices.Sort(hooks)
		slices.Sort(wantHooks)
		slices.Sort(logs)
		slices.Sort(wantLogs)
	}
	if !slices.Equal(hooks, wantHooks) {
		t.Errorf("runs calls %q, want %q", hooks, wantHooks)
	}
	mapping := expectReconciled(t, &f.services, c.serviceCase, s)
	for i := range logs {
		logs[i] = replaceIDs(logs[i], mapping)
	}
	if !slices.Equal(logs, wantLogs) && !(len(logs) == 0 && len(wantLogs) == 0) {
		t.Errorf("log entries:\n got %q\nwant %q", logs, wantLogs)
	}
	if c.Failure == nil {
		got := replaceIDs(string(jsjson.MustStringify(result)), mapping)
		if wanted := string(jsjson.MustStringify(jsValue(t, c.Result))); got != wanted {
			t.Errorf("answer:\n got %s\nwant %s", got, wanted)
		}
	}
	expectAudits(t, &f.services, c.serviceCase, s, mapping)
}

// expectAudits compares the audit entries of the call's projects with those the TypeScript call wrote.
func expectAudits(t *testing.T, f *services, c serviceCase, s *store.Store, mapping map[string]string) {
	t.Helper()
	var audits, wantAudits []string
	for id := range stateRecords(t, f, *c.After)["projects"] {
		entries, err := s.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			audits = append(audits, replaceIDs(strings.Join([]string{id, entry.ActorID, entry.Action, entry.TargetID,
				jsjson.FormatNumber(float64(entry.At))}, " "), mapping))
		}
	}
	for _, entry := range c.Audits {
		wantAudits = append(wantAudits, strings.Join([]string{entry.ProjectID, entry.ActorID, entry.Action, entry.TargetID,
			jsjson.FormatNumber(entry.At)}, " "))
	}
	slices.Sort(audits)
	slices.Sort(wantAudits)
	if !slices.Equal(audits, wantAudits) {
		t.Errorf("audit entries:\n got %q\nwant %q", audits, wantAudits)
	}
}

// expectReconciled compares every record of the store, the project definitions a reconciliation reads included,
// with those the TypeScript call ended with, the records the Go call created mapped to those the TypeScript call
// created, and answers that mapping.
func expectReconciled(t *testing.T, f *services, c serviceCase, s *store.Store) map[string]string {
	t.Helper()
	before := stateRecords(t, f, *c.Before)
	wanted := stateRecords(t, f, *c.After)
	goAfter := storeRecords(t, s)
	raws, err := s.List(t.Context(), "factoryDefinitions", nil)
	if err != nil {
		t.Fatal(err)
	}
	goAfter["factoryDefinitions"] = map[string]string{}
	for _, raw := range raws {
		value := jsValue(t, raw)
		id, _ := value.(*jsjson.Object).String("id")
		goAfter["factoryDefinitions"][id] = string(jsjson.MustStringify(value))
	}
	mapping := freshIDs(t, before, goAfter, wanted)
	for kind, records := range wanted {
		for id, text := range records {
			found := false
			for goID, goText := range goAfter[kind] {
				if goID == id || mapping[goID] == id {
					found = true
					if got := replaceIDs(goText, mapping); got != text {
						t.Errorf("%s %s:\n got %s\nwant %s", kind, id, got, text)
					}
				}
			}
			if !found {
				t.Errorf("%s %s was not written", kind, id)
			}
		}
		if len(goAfter[kind]) != len(records) {
			t.Errorf("%s: %d records, want %d", kind, len(goAfter[kind]), len(records))
		}
	}
	return mapping
}
