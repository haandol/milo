package factoryloophandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// recorded is what the TypeScript server wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-evaluation-cases.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile("testdata/typescript-evaluation-cases.json")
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

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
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

type world struct {
	fixture *jsjson.Object
	store   *store.Store
	cases   *EvaluationCases
}

// newWorld is a store of the test's own with the records the TypeScript server wrote for a merged Milo pull
// request, edited, and the evaluation cases service over it.
func newWorld(t *testing.T, edit func(kind string, record *jsjson.Object)) *world {
	t.Helper()
	fixture := recorded(t)
	s := apitest.NewDatabase(t).Store()
	seed(t, s, at(fixture, "state").(*jsjson.Object), edit)
	project := text(fixture, "ids", "project")
	if err := s.Atomic(t.Context(), func(ctx context.Context) error {
		return s.SaveSecret(ctx, project, text(fixture, "credential", "id"), store.Credential{Token: text(fixture, "credential", "token")})
	}); err != nil {
		t.Fatal(err)
	}
	now, _ := fixture.Number("now")
	c, err := platform.NewContext(platform.Dependencies{Store: s, Now: func() int64 { return int64(now) }})
	if err != nil {
		t.Fatal(err)
	}
	return &world{fixture: fixture, store: s, cases: NewEvaluationCases(c)}
}

func (w *world) pull(t *testing.T) *cstore.PullsClass {
	t.Helper()
	raw, err := w.store.Require(t.Context(), "pulls", text(w.fixture, "ids", "pull"))
	if err != nil {
		t.Fatal(err)
	}
	var pull cstore.PullsClass
	if err := cstore.Decode("pulls", raw, &pull); err != nil {
		t.Fatal(err)
	}
	return &pull
}

func (w *world) stored(t *testing.T) []json.RawMessage {
	t.Helper()
	project := text(w.fixture, "ids", "project")
	cases, err := w.store.List(t.Context(), "evaluationCases", &project)
	if err != nil {
		t.Fatal(err)
	}
	return cases
}

func (w *world) preserve(t *testing.T) []json.RawMessage {
	t.Helper()
	kept, err := w.cases.Preserve(t.Context(), w.pull(t))
	if err != nil {
		t.Fatal(err)
	}
	return kept
}

func rawJSON(values []json.RawMessage) string {
	items := make([]any, len(values))
	for i, value := range values {
		items[i] = value
	}
	return asJSON(items)
}

// tests/automation.test.ts (merges a low PR of a validated fast lane once without a human approval): the merged
// change's executed scenario becomes one evaluation case with its fixed probe and inputs, byte for byte the
// TypeScript record, and observing the merge again keeps no second case.
func TestKeepsTheExecutedScenarioOfAMergedChangeOnce(t *testing.T) {
	w := newWorld(t, nil)
	kept := w.preserve(t)
	if got, want := rawJSON(kept), asJSON(at(w.fixture, "kept")); got != want {
		t.Fatalf("kept\n got %.600s\nwant %.600s", got, want)
	}
	if again := w.preserve(t); rawJSON(again) != asJSON(at(w.fixture, "again")) {
		t.Fatalf("kept again: %s", rawJSON(again))
	}
	if stored := w.stored(t); rawJSON(stored) != asJSON(at(w.fixture, "kept")) {
		t.Fatalf("stored %d cases", len(stored))
	}
}

// A pull request that is not merged, and one Milo did not deliver for a request, add nothing.
func TestKeepsNothingOfAnUnmergedOrOtherPullRequest(t *testing.T) {
	for name, edit := range map[string]func(kind string, record *jsjson.Object){
		"open": func(kind string, record *jsjson.Object) {
			if kind == "pulls" {
				remote, _ := record.Object("remote")
				record.Set("remote", remote.Clone().Set("state", "open"))
			}
		},
		"closed": func(kind string, record *jsjson.Object) {
			if kind == "pulls" {
				remote, _ := record.Object("remote")
				record.Set("remote", remote.Clone().Set("state", "closed"))
			}
		},
		"no request": func(kind string, record *jsjson.Object) {
			if kind == "runs" && text(record, "kind") == "change" {
				record.Set("requestId", nil)
			}
		},
		"unknown run": func(kind string, record *jsjson.Object) {
			if kind == "pulls" {
				record.Set("runId", "missing")
			}
		},
	} {
		t.Run(name, func(t *testing.T) {
			w := newWorld(t, edit)
			if kept := w.preserve(t); len(kept) != 0 || len(w.stored(t)) != 0 {
				t.Fatalf("kept %s", rawJSON(kept))
			}
		})
	}
}

// editScenario edits the change run's verification result of each scenario.
func editScenario(edit func(run, result *jsjson.Object)) func(kind string, record *jsjson.Object) {
	return func(kind string, record *jsjson.Object) {
		if kind != "runs" || text(record, "kind") != "change" {
			return
		}
		for _, result := range at(record, "businessVerification", "scenarios").([]any) {
			edit(record, result.(*jsjson.Object))
		}
	}
}

// tests/automation.test.ts (keeps no evaluation case for a merged change whose scenario was accepted without
// execution evidence): a scenario met by a reading only, one that did not pass, and one without its probe,
// receipt or scenario add nothing.
func TestKeepsNoScenarioWithoutExecutedEvidence(t *testing.T) {
	for name, edit := range map[string]func(kind string, record *jsjson.Object){
		"unexecuted": editScenario(func(_, result *jsjson.Object) { result.Set("evidence", "unexecuted") }),
		"failed":     editScenario(func(_, result *jsjson.Object) { result.Set("status", "failed") }),
		"no receipt": editScenario(func(_, result *jsjson.Object) { result.Delete("probe") }),
		"no probe":   editScenario(func(run, _ *jsjson.Object) { run.Set("evaluationProbes", []any{}) }),
		"no scenario": editScenario(func(run, _ *jsjson.Object) {
			snapshot, _ := run.Object("analysisSnapshot")
			scope, _ := snapshot.Object("workScope")
			run.Set("analysisSnapshot", snapshot.Clone().Set("workScope", scope.Clone().Set("scenarios", []any{})))
		}),
	} {
		t.Run(name, func(t *testing.T) {
			w := newWorld(t, edit)
			if kept := w.preserve(t); len(kept) != 0 || len(w.stored(t)) != 0 {
				t.Fatalf("kept %s", rawJSON(kept))
			}
		})
	}
}

// testdata/typescript-evaluation-cases.json `archives`, run in order on the case the TypeScript server kept: the
// request body is read exactly (a positive safe integer revision and a reason of 1 to 4,000 characters, counted
// in code points, once trimmed), only an administrator archives, a case of another id is not found, a stale or
// archived one is a conflict, and the archived record is byte for byte the TypeScript one, its reason trimmed
// and redacted. A refused request leaves the case as it was.
func TestArchivesAsTheTypeScriptServerDoes(t *testing.T) {
	w := newWorld(t, nil)
	kept := at(w.fixture, "kept").([]any)[0].(*jsjson.Object)
	seed(t, w.store, jsjson.Obj("evaluationCases", []any{kept}), nil)
	id := text(kept, "id")
	for _, item := range at(w.fixture, "archives").([]any) {
		t.Run(text(item, "name"), func(t *testing.T) {
			before, _ := w.store.Get(t.Context(), "evaluationCases", id)
			actor := &cstore.User{ID: text(item, "actor")}
			saved, err := w.cases.Archive(t.Context(), actor, text(item, "projectId"), text(item, "id"), at(item, "input"))
			if want := text(item, "code"); want != "" {
				if codeOf(err) != domain.Code(want) {
					t.Fatalf("error %v, want %s", err, want)
				}
				if after, _ := w.store.Get(t.Context(), "evaluationCases", id); string(after) != string(before) {
					t.Fatalf("case changed: %s", after)
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if got, want := string(saved), asJSON(at(item, "record")); got != want {
				t.Fatalf("archived\n got %.600s\nwant %.600s", got, want)
			}
			if probe := at(item, "record", "probe"); asJSON(probe) != asJSON(at(kept, "probe")) {
				t.Fatal("archiving changed the probe")
			}
		})
	}
}
