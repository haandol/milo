package projectshandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recorded is what the TypeScript server wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-approvals.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-approvals.json")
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

func asJSON(value any) string {
	if _, undefined := value.(jsjson.Undefined); undefined {
		value = nil
	}
	return string(jsjson.MustStringify(value))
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

// scopeRules stands in for the requests feature's decision scope rules: everything stands unless set.
type scopeRules struct {
	assert     error
	unadopted  bool
	adoptErr   error
	incomplete bool
	coverErr   error
	asserted   []string
}

func (s *scopeRules) Assert(_ context.Context, project *cstore.Project, decision *cstore.Decision, record *jsjson.Object) error {
	if id, _ := record.String("id"); id != decision.ID {
		return errors.New("the record is another decision's")
	}
	s.asserted = append(s.asserted, project.ID+" "+decision.ID)
	return s.assert
}

func (s *scopeRules) AdoptionsReady(_ context.Context, _ *cstore.Project, decision *cstore.Decision, record *jsjson.Object) (bool, error) {
	if id, _ := record.String("id"); id != decision.ID {
		return false, errors.New("the record is another decision's")
	}
	return !s.unadopted, s.adoptErr
}

func (s *scopeRules) CoverageComplete(request *jsjson.Object, decisions []*cstore.Decision) (bool, error) {
	if !request.Has("decisionIds") || len(decisions) == 0 {
		return false, errors.New("not a request with decisions")
	}
	return !s.incomplete, s.coverErr
}

// world is a store of the test's own with the records the TypeScript server wrote for two approved
// decisions, the dependent one's code work included, and the services over it.
type world struct {
	fixture   *jsjson.Object
	store     *store.Store
	ctx       *platform.Context
	scope     *scopeRules
	approvals *Approvals
	actions   *Actions
	project   string
}

func newWorld(t *testing.T, edit func(kind string, record *jsjson.Object)) *world {
	t.Helper()
	fixture := recorded(t)
	s := apitest.NewDatabase(t).Store()
	seed(t, s, at(fixture, "state").(*jsjson.Object), edit)
	now, _ := fixture.Number("now")
	c, err := platform.NewContext(platform.Dependencies{Store: s, Now: func() int64 { return int64(now) }})
	if err != nil {
		t.Fatal(err)
	}
	scope := &scopeRules{}
	return &world{fixture: fixture, store: s, ctx: c, scope: scope, approvals: NewApprovals(c, scope),
		actions: NewActions(c), project: text(fixture, "ids", "project")}
}

func (w *world) id(name string) string { return text(w.fixture, "ids", name) }

func (w *world) raw(t *testing.T, kind store.Kind, id string) json.RawMessage {
	t.Helper()
	raw, err := w.store.Get(t.Context(), kind, id)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func (w *world) object(t *testing.T, kind store.Kind, id string) *jsjson.Object {
	t.Helper()
	object, err := record(w.raw(t, kind, id))
	if err != nil {
		t.Fatal(err)
	}
	return object
}

func typed[T any](t *testing.T, kind store.Kind, raw json.RawMessage) *T {
	t.Helper()
	value, err := decode[T](kind, raw)
	if err != nil {
		t.Fatal(err)
	}
	return value
}

func (w *world) actor(t *testing.T) *cstore.User {
	t.Helper()
	return typed[cstore.User](t, "users", w.raw(t, "users", "admin"))
}

// editRecord edits the record of the kind with the id.
func editRecord(kind, id string, edit func(record *jsjson.Object)) func(string, *jsjson.Object) {
	return func(k string, record *jsjson.Object) {
		if k == kind && text(record, "id") == id {
			edit(record)
		}
	}
}

func edits(all ...func(string, *jsjson.Object)) func(string, *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		for _, edit := range all {
			edit(kind, record)
		}
	}
}

// ids is the recorded id of the name.
func ids(t *testing.T, name string) string {
	t.Helper()
	return text(recorded(t), "ids", name)
}
