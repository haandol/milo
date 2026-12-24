package ticketshandler

import (
	"context"
	"encoding/json"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/connectors/events"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recorded is what the TypeScript server wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-ticket-reviews.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-ticket-reviews.json")
	if err != nil {
		t.Fatal(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

func at(value any, path ...string) any {
	for _, key := range path {
		value, _ = value.(*jsjson.Object).Get(key)
	}
	return value
}

func text(value any, path ...string) string {
	s, _ := at(value, path...).(string)
	return s
}

func asJSON(value any) string { return string(jsjson.MustStringify(value)) }

func unmarshal[T any](t *testing.T, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// seed stores every record, after edit changed it, at its recorded revision.
func seed(t *testing.T, s *store.Store, state *jsjson.Object, edit func(kind string, record *jsjson.Object)) {
	t.Helper()
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, kind := range state.Keys() {
			for _, item := range at(state, kind).([]any) {
				object := item.(*jsjson.Object)
				if edit != nil {
					edit(kind, object)
				}
				revision, _ := object.Number("revision")
				for expected := int64(0); expected < int64(revision); expected++ {
					if _, err := s.Put(ctx, store.Kind(kind), jsjson.MustStringify(object), expected); err != nil {
						return err
					}
				}
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
}

// trackers declares what each tracker can do, as the TypeScript connectors declared it; it reads and writes
// nothing.
type trackers struct {
	platform.EventPort
	declared map[string]events.Capabilities
}

func (t *trackers) Capabilities(provider string) events.Capabilities { return t.declared[provider] }

func declared(t *testing.T, fixture *jsjson.Object) map[string]events.Capabilities {
	t.Helper()
	all := map[string]events.Capabilities{}
	object := at(fixture, "capabilities").(*jsjson.Object)
	for _, provider := range object.Keys() {
		value := at(object, provider).(*jsjson.Object)
		flag := func(key string) bool { v, _ := value.Get(key); b, _ := v.(bool); return b }
		all[provider] = events.Capabilities{Creatable: flag("creatable"), Intake: flag("intake"), Poll: flag("poll"),
			Tickets: flag("tickets"), Reread: flag("reread"), WriteBack: flag("writeBack"),
			LabelProgress: flag("labelProgress"), TicketReviewSection: flag("ticketReviewSection"),
			TicketReviewLabel: flag("ticketReviewLabel")}
	}
	return all
}

// world is a store of the test's own with the ticket requests the TypeScript server took in, the project's
// credentials, and a context over it whose trackers declare what the TypeScript ones did.
type world struct {
	fixture *jsjson.Object
	store   *store.Store
	ctx     *platform.Context
	events  *trackers
	logged  []platform.OperationsLogEntry
}

func newWorld(t *testing.T, edit func(kind string, record *jsjson.Object)) *world {
	t.Helper()
	fixture := recorded(t)
	s := apitest.NewDatabase(t).Store()
	seed(t, s, at(fixture, "state").(*jsjson.Object), edit)
	project := text(fixture, "ids", "project")
	if err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, item := range at(fixture, "credentials").([]any) {
			if err := s.SaveSecret(ctx, project, text(item, "id"), unmarshal[store.Credential](t, at(item, "credential"))); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	now, _ := fixture.Number("now")
	w := &world{fixture: fixture, store: s, events: &trackers{declared: declared(t, fixture)}}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Events: w.events, Now: func() int64 { return int64(now) },
		OperationsLog: func(entry platform.OperationsLogEntry) { w.logged = append(w.logged, entry) }})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = c
	return w
}

func (w *world) id(name string) string { return text(w.fixture, "ids", name) }

func (w *world) object(t *testing.T, kind store.Kind, id string) *jsjson.Object {
	t.Helper()
	raw, err := w.store.Get(t.Context(), kind, id)
	if err != nil {
		t.Fatal(err)
	}
	if raw == nil {
		return nil
	}
	object, err := record(raw)
	if err != nil {
		t.Fatal(err)
	}
	return object
}

func (w *world) request(t *testing.T, name string) *cstore.WorkRequest {
	t.Helper()
	raw, err := w.store.Require(t.Context(), "requests", w.id(name))
	if err != nil {
		t.Fatal(err)
	}
	request, err := decode[cstore.WorkRequest]("requests", raw)
	if err != nil {
		t.Fatal(err)
	}
	return request
}

func (w *world) connection(t *testing.T) *cstore.EventConnection {
	t.Helper()
	raw, err := w.store.Require(t.Context(), "eventConnections", w.id("connection"))
	if err != nil {
		t.Fatal(err)
	}
	connection, err := decode[cstore.EventConnection]("eventConnections", raw)
	if err != nil {
		t.Fatal(err)
	}
	return connection
}

func (w *world) atomic(t *testing.T, work func(ctx context.Context) error) error {
	t.Helper()
	return w.store.Atomic(t.Context(), work)
}

// editRequest edits the recorded request of the name.
func editRequest(t *testing.T, name string, edit func(record *jsjson.Object)) func(string, *jsjson.Object) {
	id := text(recorded(t), "ids", name)
	return func(kind string, record *jsjson.Object) {
		if kind == "requests" && text(record, "id") == id {
			edit(record)
		}
	}
}

func edits(all ...func(string, *jsjson.Object)) func(string, *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		for _, edit := range all {
			if edit != nil {
				edit(kind, record)
			}
		}
	}
}
