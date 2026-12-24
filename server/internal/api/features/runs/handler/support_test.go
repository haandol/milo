package runshandler

import (
	"context"
	"os"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// now is the clock of the tests' contexts.
const now = 1_900_000_000_000

// recorded is what the TypeScript server wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-runs-handler.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-runs-handler.json")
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

// world is a canonical store of the test's own holding the records the TypeScript server wrote for a
// delivered request, and a context over it.
type world struct {
	store   *store.Store
	ctx     *platform.Context
	runner  *discardRunner
	project string
	request string
	change  string
}

// seed stores every record of the recorded state, after edit changed it, at its recorded revision.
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

func newWorld(t *testing.T, edit func(kind string, record *jsjson.Object)) *world {
	t.Helper()
	fixture := recorded(t)
	s := apitest.NewDatabase(t).Store()
	seed(t, s, at(fixture, "state").(*jsjson.Object), edit)
	w := &world{store: s, runner: &discardRunner{}, project: text(fixture, "ids", "project"),
		request: text(fixture, "ids", "request"), change: text(fixture, "ids", "change")}
	if err := s.Atomic(t.Context(), func(ctx context.Context) error {
		return s.SaveSecret(ctx, w.project, text(fixture, "credential", "id"), store.Credential{Token: text(fixture, "credential", "token")})
	}); err != nil {
		t.Fatal(err)
	}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Runner: w.runner, Now: func() int64 { return now }})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = c
	return w
}

func (w *world) get(t *testing.T, kind store.Kind, id string) *jsjson.Object {
	t.Helper()
	raw, err := w.store.Get(t.Context(), kind, id)
	if err != nil || raw == nil {
		t.Fatalf("%s %s: %v", kind, id, err)
	}
	value, _ := jsjson.ParseBytes(raw)
	return value.(*jsjson.Object)
}

// discardCall is one workspace removal the runner was asked for.
type discardCall struct {
	owner runtimeplatform.WorkspaceOwner
	hook  string
}

// discardRunner is a runner that only removes workspaces: each answer is the next of answers, then the last.
type discardRunner struct {
	runtimeplatform.Runner
	mu      sync.Mutex
	calls   []discardCall
	answers []func() (*rt.RuntimeDiscard, error)
}

func (r *discardRunner) DiscardWorkspace(_ context.Context, owner runtimeplatform.WorkspaceOwner, hook any) (*rt.RuntimeDiscard, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.calls = append(r.calls, discardCall{owner, asJSON(hook)})
	answer := func() (*rt.RuntimeDiscard, error) { return &rt.RuntimeDiscard{Discarded: true}, nil }
	if len(r.answers) > 0 {
		answer = r.answers[0]
		if len(r.answers) > 1 {
			r.answers = r.answers[1:]
		}
	}
	return answer()
}

// fakeRedactor removes the one secret the recorded hooks were redacted against.
type fakeRedactor struct{}

func (fakeRedactor) Redact(_ context.Context, _ string, text string) (string, error) {
	return strings.ReplaceAll(text, "sk-live-123", "[REDACTED]"), nil
}
