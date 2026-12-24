package ticketshandler

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"maps"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// services is testdata/typescript-tickets.json.gz: the calls the TypeScript tests made on the intake, the ticket
// write-back and the ticket wait, each with the records it started from and ended with, the clock, the tracker's
// answers and the hooks it called, and what it answered: the recorded TypeScript behavior.
type services struct {
	Records []string                 `json:"records"`
	States  []map[string][]int       `json:"states"`
	Secrets map[string]*storedSecret `json:"secrets"`
	Cases   []serviceCase            `json:"cases"`

	// parsed are the records, each parsed once per fixture (see record); nothing outside it edits them.
	parsed  sync.Once
	records []recordedRecord
}

// recordedRecord is a recorded record as parsed once: its id, project and revision, and its JSON in jsjson's form.
type recordedRecord struct {
	id, projectID string
	revision      int64
	text          string
}

// knownRecords are the records of every fixture read so far by their text, as recorded and in jsjson's form: a
// store lists most of them back unchanged after each call, and storeRecords takes those from here instead of
// parsing them again.
var knownRecords sync.Map // string → recordedRecord

// record is the fixture's record at index. The records are parsed on the first call, once per fixture, so the
// replays that list a record set again and again read each record's JSON once; what it answers are strings,
// which no caller can change for another.
func (f *services) record(t *testing.T, index int) recordedRecord {
	t.Helper()
	f.parsed.Do(func() {
		records := make([]recordedRecord, len(f.Records))
		for i, text := range f.Records {
			object := jsValue(t, []byte(text)).(*jsjson.Object)
			id, _ := object.String("id")
			projectID, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			records[i] = recordedRecord{id: id, projectID: projectID, revision: int64(revision), text: string(jsjson.MustStringify(object))}
			knownRecords.Store(text, records[i])
			knownRecords.Store(records[i].text, records[i])
		}
		f.records = records
	})
	if len(f.records) != len(f.Records) {
		t.Fatal("the fixture's records were not read")
	}
	return f.records[index]
}

type storedSecret struct {
	ProjectID  string           `json:"projectId"`
	ID         string           `json:"id"`
	Credential store.Credential `json:"credential"`
}

type serviceCase struct {
	Test          string                     `json:"test"`
	Call          string                     `json:"call"`
	Args          json.RawMessage            `json:"args"`
	Now           float64                    `json:"now"`
	Origins       []string                   `json:"origins"`
	Capabilities  map[string]json.RawMessage `json:"capabilities"`
	Absent        []string                   `json:"absent"`
	ConflictFirst bool                       `json:"conflictFirst"`
	Tracker       []trackerCall              `json:"tracker"`
	Hooks         []struct {
		Hook string   `json:"hook"`
		Args []string `json:"args"`
	} `json:"hooks"`
	Before *int `json:"before"`
	After  *int `json:"after"`
	Audits []struct {
		ProjectID string  `json:"projectId"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"audits"`
	Result  json.RawMessage `json:"result"`
	Failure *string         `json:"failure"`
}

// trackerCall is one call the TypeScript service made on the tracker port and what the tracker answered.
type trackerCall struct {
	Operation  string `json:"operation"`
	Connection struct {
		ID       string  `json:"id"`
		Revision float64 `json:"revision"`
	} `json:"connection"`
	Credential json.RawMessage   `json:"credential"`
	Input      json.RawMessage   `json:"input"`
	Sending    bool              `json:"sending"`
	Callbacks  []json.RawMessage `json:"callbacks"`
	Answer     json.RawMessage   `json:"answer"`
	Failure    *string           `json:"failure"`
	Now        float64           `json:"now"`
}

var loadedServices = sync.OnceValues(func() (*services, error) {
	file, err := os.Open("testdata/typescript-tickets.json.gz")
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
	var f services
	return &f, json.Unmarshal(data, &f)
})

func jsValue(t *testing.T, raw []byte) any {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatalf("parse %.200s: %v", raw, err)
	}
	return value
}

// canonical is a JSON value with object keys sorted, for comparing values whose key order no rule fixes.
func canonical(value any) string {
	switch v := value.(type) {
	case *jsjson.Object:
		keys := slices.Clone(v.Keys())
		sort.Strings(keys)
		parts := make([]string, 0, len(keys))
		for _, key := range keys {
			item, _ := v.Get(key)
			if item == nil {
				continue
			}
			parts = append(parts, string(jsjson.MustStringify(key))+":"+canonical(item))
		}
		return "{" + strings.Join(parts, ",") + "}"
	case []any:
		parts := make([]string, len(v))
		for i, item := range v {
			parts[i] = canonical(item)
		}
		return "[" + strings.Join(parts, ",") + "]"
	}
	return string(jsjson.MustStringify(value))
}

// conflictingStore fails its first transaction with conflict, as the TypeScript test's spy on the store did.
type conflictingStore struct {
	*store.Store
	failed bool
}

func (s *conflictingStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	if !s.failed {
		s.failed = true
		return domain.NewError(domain.Conflict)
	}
	return s.Store.Atomic(ctx, operation)
}

// replayed answers the tracker port as the TypeScript tracker answered the recorded call: each operation in the
// recorded order, its input as the TypeScript service sent it, its callbacks made again, and the clock moved to
// the time the TypeScript call read after it.
type replayed struct {
	t        *testing.T
	declared map[string]events.Capabilities
	calls    []trackerCall
	next     int
	now      *int64
	mismatch []string
}

func (r *replayed) Capabilities(provider string) events.Capabilities { return r.declared[provider] }

func (r *replayed) take(operation string, connection cstore.EventConnection, credential events.Credential, input any) (*trackerCall, error) {
	if r.next >= len(r.calls) {
		r.mismatch = append(r.mismatch, "an extra "+operation)
		return nil, domain.NewError(domain.InternalError)
	}
	call := &r.calls[r.next]
	r.next++
	if call.Operation != operation {
		r.mismatch = append(r.mismatch, fmt.Sprintf("%s where TypeScript called %s", operation, call.Operation))
		return nil, domain.NewError(domain.InternalError)
	}
	if connection.ID != call.Connection.ID || connection.Revision != call.Connection.Revision {
		r.mismatch = append(r.mismatch, fmt.Sprintf("%s of connection %s@%v, want %s@%v", operation, connection.ID,
			connection.Revision, call.Connection.ID, call.Connection.Revision))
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
		r.mismatch = append(r.mismatch, operation+" credential "+got+", want "+want)
	}
	if got, want := canonical(input), canonical(jsValue(r.t, call.Input)); got != want {
		r.mismatch = append(r.mismatch, operation+" input\n got "+got+"\nwant "+want)
	}
	return call, nil
}

// answered moves the clock and answers the recorded failure, if any.
func (r *replayed) answered(call *trackerCall) error {
	*r.now = int64(call.Now)
	if call.Failure != nil {
		if *call.Failure == "thrown" {
			return fmt.Errorf("a tracker failure")
		}
		return domain.NewError(domain.Code(*call.Failure))
	}
	return nil
}

func (r *replayed) Poll(_ context.Context, connection cstore.EventConnection, credential events.Credential, options events.PollOptions) (*events.PollResult, error) {
	input := []any{jsjson.Obj("timeoutMs", orNull(options.TimeoutMS), "now", orNull(options.Now))}
	call, err := r.take("poll", connection, credential, input)
	if err != nil {
		return nil, err
	}
	if err := r.answered(call); err != nil {
		return nil, err
	}
	answer := jsValue(r.t, call.Answer).(*jsjson.Object)
	result := &events.PollResult{}
	list, _ := answer.Get("events")
	for _, item := range list.([]any) {
		event, ok := eventOf(item)
		if !ok {
			r.t.Fatalf("recorded event %s", jsjson.MustStringify(item))
		}
		result.Events = append(result.Events, event)
	}
	if cursor, ok := answer.String("cursor"); ok {
		result.Cursor = &cursor
	}
	more, _ := answer.Get("more")
	result.More, _ = more.(bool)
	if sweep, ok := answer.Get("sweep"); ok {
		result.Sweep.Present = true
		if object, ok := sweep.(*jsjson.Object); ok {
			var value cstore.EventPollSweep
			if err := json.Unmarshal(jsjson.MustStringify(object), &value); err != nil {
				r.t.Fatal(err)
			}
			result.Sweep = cstore.Of(value)
		}
	}
	return result, nil
}

func (r *replayed) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	r.mismatch = append(r.mismatch, "a ticket read the TypeScript call did not make")
	return nil, domain.NewError(domain.InternalError)
}

func (r *replayed) TicketAccess(_ context.Context, connection cstore.EventConnection, credential events.Credential) (events.TicketAccess, error) {
	call, err := r.take("ticketAccess", connection, credential, []any{})
	if err != nil {
		return events.TicketAccess{}, err
	}
	if err := r.answered(call); err != nil {
		return events.TicketAccess{}, err
	}
	answer := jsValue(r.t, call.Answer).(*jsjson.Object)
	access := events.TicketAccess{}
	access.State, _ = answer.String("state")
	if reason, ok := answer.String("reason"); ok {
		access.Reason = &reason
	}
	return access, nil
}

func (r *replayed) TicketWrite(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketWrite,
	sending events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	states, err := json.Marshal(input.States)
	if err != nil {
		r.t.Fatal(err)
	}
	given := jsjson.Obj("objectId", input.ObjectID, "url", orNull(input.URL), "commentId", orNull(input.CommentID),
		"body", input.Body, "marker", input.Marker, "stage", textOrNull(input.Stage), "states", jsValue(r.t, states))
	call, err := r.take("ticketWrite", connection, credential, given)
	if err != nil {
		return events.TicketWriteOutcome{}, err
	}
	if call.Sending != (sending != nil) {
		r.mismatch = append(r.mismatch, "ticketWrite sending callback given differently")
	}
	for _, raw := range call.Callbacks {
		state, _ := jsValue(r.t, raw).(*jsjson.Object).String("sending")
		if sending != nil {
			if err := sending(ctx, state); err != nil {
				r.mismatch = append(r.mismatch, "sending failed: "+err.Error())
			}
		}
	}
	if err := r.answered(call); err != nil {
		return events.TicketWriteOutcome{}, err
	}
	answer := jsValue(r.t, call.Answer).(*jsjson.Object)
	outcome := events.TicketWriteOutcome{}
	outcome.CommentID, _ = answer.String("commentId")
	transitioned, _ := answer.Get("transitioned")
	outcome.Transitioned, _ = transitioned.(bool)
	if state, ok := answer.Get("state"); ok {
		outcome.State.Present = true
		if text, ok := state.(string); ok {
			outcome.State = cstore.Of(text)
		}
	}
	return outcome, nil
}

func (r *replayed) TicketReview(ctx context.Context, connection cstore.EventConnection, credential events.Credential,
	input events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	given := jsjson.Obj("objectId", input.ObjectID, "url", orNull(input.URL), "section", orNull(input.Section), "label", orNull(input.Label))
	call, err := r.take("ticketReview", connection, credential, given)
	if err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	for _, raw := range call.Callbacks {
		callback := jsValue(r.t, raw).(*jsjson.Object)
		title, _ := callback.String("title")
		text, _ := callback.String("text")
		want, _ := callback.Get("unchanged")
		got, err := input.Unchanged(ctx, title, text)
		if err != nil || got != want {
			r.mismatch = append(r.mismatch, fmt.Sprintf("unchanged(%q, %q) = %v, want %v", title, text, got, want))
		}
	}
	if err := r.answered(call); err != nil {
		return events.TicketReviewWriteResult{}, err
	}
	outcome, _ := jsValue(r.t, call.Answer).(*jsjson.Object).String("outcome")
	return events.TicketReviewWriteResult{Outcome: outcome}, nil
}

// eventOf reads a recorded event as the event port gives it; false when its members are not of the event
// contract's types, which only a test's own event can be.
func eventOf(value any) (events.IncomingEvent, bool) {
	object, ok := value.(*jsjson.Object)
	if !ok {
		return events.IncomingEvent{}, false
	}
	text := func(o *jsjson.Object, key string) (string, bool) { s, ok := o.String(key); return s, ok }
	nullableText := func(o *jsjson.Object, key string) (*string, bool) {
		value, present := o.Get(key)
		if !present || value == nil {
			return nil, true
		}
		s, ok := value.(string)
		return &s, ok
	}
	nullableNumber := func(o *jsjson.Object, key string) (*float64, bool) {
		value, present := o.Get(key)
		if !present || value == nil {
			return nil, true
		}
		n, ok := value.(float64)
		return &n, ok
	}
	for _, key := range object.Keys() {
		if !slices.Contains([]string{"objectId", "revision", "occurredAt", "kind", "title", "body", "url", "ticket"}, key) {
			return events.IncomingEvent{}, false
		}
	}
	var event events.IncomingEvent
	var okAll [6]bool
	event.ObjectID, okAll[0] = text(object, "objectId")
	event.Revision, okAll[1] = text(object, "revision")
	event.OccurredAt, okAll[2] = object.Number("occurredAt")
	kind, kindOK := text(object, "kind")
	event.Kind, okAll[3] = runtime.EventKind(kind), kindOK
	event.Title, okAll[4] = text(object, "title")
	event.Body, okAll[5] = text(object, "body")
	var urlOK bool
	event.URL, urlOK = nullableText(object, "url")
	for _, ok := range okAll {
		if !ok {
			return events.IncomingEvent{}, false
		}
	}
	if !urlOK {
		return events.IncomingEvent{}, false
	}
	if raw, present := object.Get("ticket"); present && raw != nil {
		metadata, ok := raw.(*jsjson.Object)
		if !ok {
			return events.IncomingEvent{}, false
		}
		for _, key := range metadata.Keys() {
			if !slices.Contains([]string{"identifier", "state", "labels", "priority", "createdAt"}, key) {
				return events.IncomingEvent{}, false
			}
		}
		ticket := &events.Ticket{}
		var oks [4]bool
		ticket.Identifier, oks[0] = nullableText(metadata, "identifier")
		ticket.State, oks[1] = nullableText(metadata, "state")
		ticket.Priority, oks[2] = nullableNumber(metadata, "priority")
		ticket.CreatedAt, oks[3] = nullableNumber(metadata, "createdAt")
		for _, ok := range oks {
			if !ok {
				return events.IncomingEvent{}, false
			}
		}
		labels, ok := metadata.Get("labels")
		list, isList := labels.([]any)
		if !ok || !isList {
			return events.IncomingEvent{}, false
		}
		ticket.Labels = []string{}
		for _, label := range list {
			s, ok := label.(string)
			if !ok {
				return events.IncomingEvent{}, false
			}
			ticket.Labels = append(ticket.Labels, s)
		}
		event.Ticket = ticket
	}
	return event, true
}

func capabilitiesOf(t *testing.T, raw json.RawMessage) events.Capabilities {
	var flags struct {
		Creatable, Intake, Poll, Tickets, Reread bool
		WriteBack                                bool `json:"writeBack"`
		LabelProgress                            bool `json:"labelProgress"`
		TicketReviewSection                      bool `json:"ticketReviewSection"`
		TicketReviewLabel                        bool `json:"ticketReviewLabel"`
	}
	if err := json.Unmarshal(raw, &flags); err != nil {
		t.Fatal(err)
	}
	return events.Capabilities{Creatable: flags.Creatable, Intake: flags.Intake, Poll: flags.Poll,
		Tickets: flags.Tickets, Reread: flags.Reread, WriteBack: flags.WriteBack, LabelProgress: flags.LabelProgress,
		TicketReviewSection: flags.TicketReviewSection, TicketReviewLabel: flags.TicketReviewLabel}
}

// TestServicesAsTypeScript makes every call testdata/typescript-tickets.json.gz recorded on the Go services, on a
// store holding the records the TypeScript call started from, and compares its answer or failure, every record
// afterwards (its JSON, keys in order), the audit entries, the tracker calls with their inputs and the hooks it
// called. Each TypeScript test's calls run in its order on a store of its own.
func TestServicesAsTypeScript(t *testing.T) {
	f, err := loadedServices()
	if err != nil {
		t.Fatal(err)
	}
	var order []string
	groups := map[string][]serviceCase{}
	for _, c := range f.Cases {
		// Contract change (requests/intake, 2026-12-08: webhooks removed): Milo receives no webhook delivery, so
		// the recorded deliveries have no Go call to replay (the route tests show the route is gone). Each case
		// starts from its own recorded records, so dropping one changes no other.
		if c.Call == "webhook" {
			continue
		}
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
			// The records a call leaves are compared as the database holds them, members this release does
			// not know included.
			recorded := db.Recorded()
			pool := db.Pool(2)
			t.Cleanup(pool.Close)
			for index, c := range groups[name] {
				t.Run(fmt.Sprintf("%d %s", index, c.Call), func(t *testing.T) { replay(t, f, c, s, recorded, pool) })
			}
		})
	}
}

// stateRecords are the records of a record set by kind and id, each as its JSON. The maps are the caller's own.
func stateRecords(t *testing.T, f *services, index int) map[string]map[string]string {
	out := map[string]map[string]string{}
	for kind, items := range f.States[index] {
		out[kind] = map[string]string{}
		for _, item := range items {
			r := f.record(t, item)
			out[kind][r.id] = r.text
		}
	}
	return out
}

// reset empties the store and writes the record set into it as it stands, each record at its revision.
func reset(t *testing.T, f *services, c serviceCase, s *store.Store, pool *pgxpool.Pool) {
	t.Helper()
	ctx := t.Context()
	if _, err := pool.Exec(ctx, "TRUNCATE documents, revisions, audit, secrets"); err != nil {
		t.Fatal(err)
	}
	if c.Before == nil {
		return
	}
	batch := []string{}
	arguments := []any{}
	for kind, items := range f.States[*c.Before] {
		for _, item := range items {
			r := f.record(t, item)
			n := len(arguments)
			batch = append(batch, fmt.Sprintf("($%d,$%d,$%d,$%d,$%d)", n+1, n+2, n+3, n+4, n+5))
			arguments = append(arguments, kind, r.id, r.projectID, r.revision, r.text)
		}
	}
	if len(batch) > 0 {
		values := strings.Join(batch, ",")
		if _, err := pool.Exec(ctx, "INSERT INTO documents(kind,id,project_id,revision,body) VALUES "+values, arguments...); err != nil {
			t.Fatal(err)
		}
		if _, err := pool.Exec(ctx, "INSERT INTO revisions(kind,id,project_id,revision,body) VALUES "+values, arguments...); err != nil {
			t.Fatal(err)
		}
	}
	projects := map[string]bool{}
	for id := range stateRecords(t, f, *c.Before)["projects"] {
		projects[id] = true
	}
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for _, key := range slices.Sorted(maps.Keys(f.Secrets)) {
			if secret := f.Secrets[key]; secret != nil && projects[secret.ProjectID] {
				if err := s.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
					return err
				}
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

// freshIDs maps the ids of the records the Go call created, and the credentials of new connections, to those the
// TypeScript call created: a new record is the TypeScript one that reads the same once both ids are set aside and
// the ids mapped so far are replaced, matched again until nothing more matches; a last one of a kind left on
// each side is mapped too, so its differences show.
func freshIDs(t *testing.T, before, goAfter, tsAfter map[string]map[string]string) map[string]string {
	mapping := map[string]string{}
	fresh := func(kind string, mine, theirs map[string]string, mapped func(string) bool) []string {
		var ids []string
		for id := range mine {
			if _, old := before[kind][id]; !old && !mapped(id) {
				if _, both := theirs[id]; !both {
					ids = append(ids, id)
				}
			}
		}
		sort.Strings(ids)
		return ids
	}
	signature := func(text string) string {
		object := jsValue(t, []byte(text)).(*jsjson.Object).Clone().Set("id", "")
		if object.Has("credentialId") {
			object.Set("credentialId", "")
		}
		return string(jsjson.MustStringify(object))
	}
	link := func(kind, goID, tsID string) {
		mapping[goID] = tsID
		if kind == "eventConnections" {
			var a, b cstore.EventConnection
			if json.Unmarshal([]byte(goAfter[kind][goID]), &a) == nil && json.Unmarshal([]byte(tsAfter[kind][tsID]), &b) == nil {
				mapping[a.CredentialID] = b.CredentialID
			}
		}
	}
	targets := func() map[string]bool {
		taken := map[string]bool{}
		for _, id := range mapping {
			taken[id] = true
		}
		return taken
	}
	for changed := true; changed; {
		changed = false
		for kind := range tsAfter {
			taken := targets()
			goNew := fresh(kind, goAfter[kind], tsAfter[kind], func(id string) bool { _, ok := mapping[id]; return ok })
			tsNew := fresh(kind, tsAfter[kind], goAfter[kind], func(id string) bool { return taken[id] })
			bySignature := map[string][]string{}
			for _, id := range tsNew {
				key := signature(tsAfter[kind][id])
				bySignature[key] = append(bySignature[key], id)
			}
			for _, id := range goNew {
				if found := bySignature[signature(replaceIDs(goAfter[kind][id], mapping))]; len(found) == 1 {
					link(kind, id, found[0])
					changed = true
				}
			}
		}
	}
	for kind := range tsAfter {
		taken := targets()
		goNew := fresh(kind, goAfter[kind], tsAfter[kind], func(id string) bool { _, ok := mapping[id]; return ok })
		tsNew := fresh(kind, tsAfter[kind], goAfter[kind], func(id string) bool { return taken[id] })
		if len(goNew) == 1 && len(tsNew) == 1 {
			link(kind, goNew[0], tsNew[0])
		}
	}
	return mapping
}

func replaceIDs(text string, mapping map[string]string) string {
	for from, to := range mapping {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

func storeRecords(t *testing.T, s *store.Store) map[string]map[string]string {
	out := map[string]map[string]string{}
	for _, kind := range []store.Kind{"users", "memberships", "projects", "profiles", "baselines", "eventConnections",
		"eventReceipts", "requests", "runs", "pulls", "ticketStatuses", "ticketReviews"} {
		raws, err := s.List(t.Context(), kind, nil)
		if err != nil {
			t.Fatal(err)
		}
		out[string(kind)] = map[string]string{}
		for _, raw := range raws {
			if known, ok := knownRecords.Load(string(raw)); ok {
				out[string(kind)][known.(recordedRecord).id] = known.(recordedRecord).text
				continue
			}
			value := jsValue(t, raw)
			id, _ := value.(*jsjson.Object).String("id")
			out[string(kind)][id] = string(jsjson.MustStringify(value))
		}
	}
	return out
}

func actorOf(t *testing.T, c *platform.Context, id string) *cstore.User {
	t.Helper()
	raw, err := c.Store.Require(t.Context(), "users", id)
	if err != nil {
		t.Fatal(err)
	}
	user, err := decode[cstore.User]("users", raw)
	if err != nil {
		t.Fatal(err)
	}
	return user
}

func viewObject(view *TicketView) any {
	if view == nil {
		return nil
	}
	lines := make([]any, len(view.Lines))
	for i, line := range view.Lines {
		lines[i] = line
	}
	var review any
	if view.TicketReview != nil {
		review = jsjson.Obj("digest", view.TicketReview.Digest, "status", string(view.TicketReview.Status),
			"section", view.TicketReview.Section, "labelConfirmed", view.TicketReview.LabelConfirmed)
	}
	return jsjson.Obj("stage", textOrNull(view.Stage), "lines", lines, "ticketReview", review)
}

// replayContext is a context over the store whose clock stands at the call's time and whose tracker port
// answers as the TypeScript tracker answered the call.
func replayContext(t *testing.T, c serviceCase, s *store.Store) (*platform.Context, *replayed) {
	t.Helper()
	now := int64(c.Now)
	tracker := &replayed{t: t, declared: map[string]events.Capabilities{}, calls: c.Tracker, now: &now}
	for provider, raw := range c.Capabilities {
		declared := capabilitiesOf(t, raw)
		// A TypeScript tracker port without ticket review marks writes none; one without the section capability
		// is the same to the write-back.
		if c.Call == "reconcile" && slices.Contains(c.Absent, "ticketReview") {
			declared.TicketReviewSection = false
		}
		tracker.declared[provider] = declared
	}
	var state platform.StateStore = s
	if c.ConflictFirst {
		state = &conflictingStore{Store: s}
	}
	ctx, err := platform.NewContext(platform.Dependencies{Store: state, Events: tracker, Origins: c.Origins,
		Now: func() int64 { return now }})
	if err != nil {
		t.Fatal(err)
	}
	return ctx, tracker
}

// replay makes one recorded call on the Go services and compares it with the TypeScript call.
func replay(t *testing.T, f *services, c serviceCase, s, recorded *store.Store, pool *pgxpool.Pool) {
	args := jsValue(t, c.Args)
	if c.Call == "ticketView" {
		set := f.States[*c.Before]
		var requests []*cstore.WorkRequest
		var runs []*cstore.RunsClass
		var pulls []*cstore.PullsClass
		decodeRecords(t, f, "requests", set["requests"], &requests)
		decodeRecords(t, f, "runs", set["runs"], &runs)
		decodeRecords(t, f, "pulls", set["pulls"], &pulls)
		list := args.([]any)
		var children *Children
		if len(list) > 0 && list[0] != nil {
			object := list[0].(*jsjson.Object)
			finished, _ := object.Number("finished")
			total, _ := object.Number("total")
			children = &Children{Finished: int(finished), Total: int(total)}
		}
		state := TicketReviewState{}
		if len(list) > 1 && list[1] != nil {
			state = reviewStateOf(t, list[1].(*jsjson.Object))
		}
		got := canonical(viewObject(ViewTicket(requests, runs, pulls, children, state, false)))
		if want := canonical(jsValue(t, c.Result)); got != want {
			t.Fatalf("view\n got %s\nwant %s", got, want)
		}
		return
	}
	reset(t, f, c, s, pool)
	ctx, tracker := replayContext(t, c, s)
	var hooks []string
	intake := NewIntake(ctx)
	intake.OnRemoved = func(_ context.Context, connectionID, objectID string) error {
		hooks = append(hooks, "onRemoved "+connectionID+" "+objectID)
		return nil
	}
	object, _ := args.(*jsjson.Object)
	str := func(key string) string { s, _ := object.String(key); return s }
	if raw, _ := object.Object("raw"); c.Call == "create" && raw != nil && raw.Has("webhookSecret") {
		// Contract change (requests/intake, 2026-12-08: webhooks removed): a new connection no longer takes a
		// webhook secret. The TypeScript service stored one; Go refuses the connection and stores nothing.
		_, failure := intake.Create(t.Context(), actorOf(t, ctx, str("actor")), str("projectId"), raw)
		if codeOf(failure) != domain.InvalidInput {
			t.Fatalf("failure = %v, want invalid_input", failure)
		}
		expectRecords(t, f, c, s, *c.Before)
		for id := range stateRecords(t, f, *c.Before)["projects"] {
			if entries, err := s.History(t.Context(), id, 0, store.PageSize); err != nil || len(entries) != 0 {
				t.Fatalf("audit entries %v (%v), want none", entries, err)
			}
		}
		return
	}
	until := func() int64 {
		value, _ := object.Number("until")
		return int64(value)
	}
	var result any
	var rawResult []byte
	var failure error
	rejectedByType := false
	switch c.Call {
	case "create":
		raw, _ := object.Get("raw")
		rawResult, failure = intake.Create(t.Context(), actorOf(t, ctx, str("actor")), str("projectId"), raw)
	case "writeBack":
		input, _ := object.Object("input")
		enabled, _ := input.Get("enabled")
		revision, _ := input.Number("revision")
		on, _ := enabled.(bool)
		rawResult, failure = intake.WriteBack(t.Context(), actorOf(t, ctx, str("actor")), str("projectId"), str("id"), on, revision)
	case "poll":
		var count int
		count, failure = intake.Poll(t.Context(), actorOf(t, ctx, str("actor")), str("id"), until(), nil)
		result = float64(count)
	case "pollScheduled":
		var count int
		count, failure = intake.PollScheduled(t.Context(), str("id"), until(), nil)
		result = float64(count)
	case "receive":
		value, _ := object.Get("event")
		event, ok := eventOf(value)
		if !ok {
			// A member of another type than the event contract's is an event only a test can make; the event
			// port's type has no room for it.
			rejectedByType = true
			failure = domain.NewError(domain.InvalidInput)
			break
		}
		rawResult, failure = intake.Receive(t.Context(), str("connectionId"), event)
	case "reconcile":
		bound := Unbounded
		if value, ok := object.Number("until"); ok {
			bound = value
		}
		failure = NewTicketWriteBack(ctx).Reconcile(t.Context(), str("projectId"), bound)
	case "waitsForTicket":
		value, _ := object.Get("request")
		request, err := decode[cstore.WorkRequest]("requests", jsjson.MustStringify(value))
		if err != nil {
			t.Fatal(err)
		}
		var waits bool
		waits, failure = WaitsForTicket(t.Context(), ctx.Store, request)
		result = waits
	default:
		t.Fatalf("unknown call %s", c.Call)
	}
	if rawResult != nil {
		result = jsValue(t, rawResult)
	}
	if c.Failure != nil {
		if failure == nil || codeOf(failure) != domain.Code(*c.Failure) && *c.Failure != "thrown" {
			t.Fatalf("failure = %v, want %s", failure, *c.Failure)
		}
	} else if failure != nil {
		t.Fatalf("failure = %v (%s), want none", failure, codeOf(failure))
	}
	if rejectedByType {
		return
	}
	if len(tracker.mismatch) > 0 {
		t.Errorf("tracker calls:\n%s", strings.Join(tracker.mismatch, "\n"))
	}
	if tracker.next != len(tracker.calls) {
		t.Errorf("tracker calls: %d made, TypeScript made %d", tracker.next, len(tracker.calls))
	}
	var wantHooks []string
	for _, hook := range c.Hooks {
		wantHooks = append(wantHooks, hook.Hook+" "+strings.Join(hook.Args, " "))
	}
	if !slices.Equal(hooks, wantHooks) {
		t.Errorf("hooks %q, want %q", hooks, wantHooks)
	}
	wantedAfter, wantedResult := stateRecords(t, f, *c.After), jsValue(t, c.Result)
	if c.Call == "receive" && c.Failure == nil {
		wantedAfter, wantedResult = attachedAlarm(t, stateRecords(t, f, *c.Before), wantedAfter, object, wantedResult)
	}
	mapping := expectRecordsOf(t, f, c, recorded, wantedAfter)
	if c.Failure == nil {
		got := replaceIDs(string(jsjson.MustStringify(result)), mapping)
		if wanted := string(jsjson.MustStringify(wantedResult)); got != wanted {
			t.Errorf("answer:\n got %s\nwant %s", got, wanted)
		}
	}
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
	if c.Call == "create" && c.Failure == nil {
		for goID, tsID := range mapping {
			for _, secret := range f.Secrets {
				if secret == nil || secret.ID != tsID {
					continue
				}
				credential, err := s.Secret(t.Context(), secret.ProjectID, goID)
				if err != nil || canonicalJSON(t, credential) != canonicalJSON(t, secret.Credential) {
					t.Errorf("credential %+v, want %+v (%v)", credential, secret.Credential, err)
				}
			}
		}
	}
}

// expectRecords compares every record of the store with those of the record set want, the records the Go call
// created mapped to those the TypeScript call created, and answers that mapping.
func expectRecords(t *testing.T, f *services, c serviceCase, s *store.Store, want int) map[string]string {
	t.Helper()
	return expectRecordsOf(t, f, c, s, stateRecords(t, f, want))
}

// attachedAlarm is what a recorded receipt of an alarm's ALARM leaves when the alarm's latest request had not
// ended: the TypeScript server, which predates that rule, started the alarm's next revision for it. Now no
// request starts — the receive answers null — and the receipt names the open request instead. Any other
// receive is as recorded.
func attachedAlarm(t *testing.T, before, after map[string]map[string]string, args *jsjson.Object, result any) (map[string]map[string]string, any) {
	t.Helper()
	event, _ := args.Object("event")
	if kind, _ := event.String("kind"); kind != "alarm" {
		return after, result
	}
	var started *cstore.WorkRequest
	for id, text := range after["requests"] {
		if _, existed := before["requests"][id]; existed {
			continue
		}
		request, err := decode[cstore.WorkRequest]("requests", []byte(text))
		if err != nil {
			t.Fatal(err)
		}
		started = request
	}
	if started == nil || started.PredecessorID == nil {
		return after, result
	}
	previous, ok := before["requests"][*started.PredecessorID]
	if !ok {
		return after, result
	}
	open, err := decode[cstore.WorkRequest]("requests", []byte(previous))
	if err != nil {
		t.Fatal(err)
	}
	switch open.State {
	case cstore.WorkRequestStateCancelled, cstore.WorkRequestStateNoChange, cstore.WorkRequestStateDone:
		return after, result
	}
	adjusted := map[string]map[string]string{}
	for kind, records := range after {
		adjusted[kind] = map[string]string{}
		for id, text := range records {
			if kind == "requests" && id == started.ID {
				continue
			}
			if _, existed := before[kind][id]; kind == "eventReceipts" && !existed {
				text = strings.Replace(text, `"requestId":"`+started.ID+`"`, `"requestId":"`+open.ID+`"`, 1)
			}
			adjusted[kind][id] = text
		}
	}
	return adjusted, nil
}

// expectRecordsOf checks that the store holds the wanted records, new records matched to the recorded ones by
// their ids' places, and answers that mapping.
func expectRecordsOf(t *testing.T, f *services, c serviceCase, s *store.Store, wanted map[string]map[string]string) map[string]string {
	t.Helper()
	before := stateRecords(t, f, *c.Before)
	goAfter := storeRecords(t, s)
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

func canonicalJSON(t *testing.T, value any) string {
	raw, err := json.Marshal(value)
	if err != nil {
		t.Fatal(err)
	}
	return canonical(jsValue(t, raw))
}

func decodeRecords[T any](t *testing.T, f *services, kind string, items []int, out *[]*T) {
	t.Helper()
	for _, item := range items {
		decoded, err := decode[T](store.Kind(kind), []byte(f.Records[item]))
		if err != nil {
			t.Fatalf("%s: %v", kind, err)
		}
		*out = append(*out, decoded)
	}
}

func reviewStateOf(t *testing.T, object *jsjson.Object) TicketReviewState {
	flag := func(key string) bool { value, _ := object.Get(key); b, _ := value.(bool); return b }
	text := func(key string) *string {
		if value, ok := object.String(key); ok {
			return &value
		}
		return nil
	}
	state := TicketReviewState{Needed: flag("needed"), Seal: text("seal"), Payload: text("payload"), Failed: flag("failed"),
		Labelled: flag("labelled"), Unapplied: flag("unapplied")}
	if review, ok := object.Object("review"); ok {
		decoded, err := decode[cstore.TicketReview]("ticketReviews", jsjson.MustStringify(review))
		if err != nil {
			t.Fatal(err)
		}
		state.Review = decoded
	}
	if questions, ok := object.Get("questions"); ok {
		for _, question := range questions.([]any) {
			state.Questions = append(state.Questions, question.(string))
		}
	}
	return state
}

// textOrNull is a string pointer's value, or null for none.
func textOrNull[T ~string](value *T) any {
	if value == nil {
		return nil
	}
	return string(*value)
}
