package profilehandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

var (
	recordedOnce  sync.Once
	recordedValue *jsjson.Object
)

// recorded is what the TypeScript server wrote and answered (the recorded TypeScript behavior,
// testdata/typescript-profile-handler.json).
func recorded(t *testing.T) *jsjson.Object {
	t.Helper()
	recordedOnce.Do(func() {
		raw, err := os.ReadFile("testdata/typescript-profile-handler.json")
		if err != nil {
			t.Fatal(err)
		}
		value, err := jsjson.ParseBytes(raw)
		if err != nil {
			t.Fatal(err)
		}
		recordedValue = value.(*jsjson.Object)
	})
	return recordedValue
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

// into decodes a recorded JSON value into a Go value without the contract's validation.
func into[T any](t *testing.T, value any) T {
	t.Helper()
	var result T
	if err := json.Unmarshal(jsjson.MustStringify(value), &result); err != nil {
		t.Fatal(err)
	}
	return result
}

// seed stores every record of a recorded state, at its recorded revision.
func seed(t *testing.T, s *store.Store, state *jsjson.Object) {
	t.Helper()
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, kind := range state.Keys() {
			for _, item := range at(state, kind).([]any) {
				object := item.(*jsjson.Object)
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

// world is a canonical store of the test's own holding a recorded case's records, with the project's source
// credential sealed, and a context over it with the fake source.
type world struct {
	store   *store.Store
	ctx     *platform.Context
	source  *fakeSource
	project string
	actor   *cstore.User
	now     int64
}

func newWorld(t *testing.T, scenario *jsjson.Object) *world {
	t.Helper()
	fixture := recorded(t)
	s := apitest.NewDatabase(t).Store()
	if state, ok := at(scenario, "state").(*jsjson.Object); ok {
		seed(t, s, state)
	}
	project := text(scenario, "project")
	if err := s.Atomic(t.Context(), func(ctx context.Context) error {
		return s.SaveSecret(ctx, project, text(scenario, "credential", "id"), store.Credential{Token: text(scenario, "credential", "token")})
	}); err != nil {
		t.Fatal(err)
	}
	now, _ := fixture.Number("now")
	w := &world{store: s, source: &fakeSource{snapshots: map[string]*rt.RuntimeSnapshot{}}, project: project, now: int64(now)}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Source: w.source, Now: func() int64 { return w.now }})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = c
	if w.actor, err = c.User(t.Context(), "admin"); err != nil {
		t.Fatal(err)
	}
	if probe, ok := at(scenario, "probe").(*jsjson.Object); ok {
		w.source.probe = into[probeAnswer](t, probe).result()
	}
	if snapshot, ok := at(scenario, "snapshot").(*jsjson.Object); ok {
		value := into[rt.RuntimeSnapshot](t, snapshot)
		w.source.snapshots[value.SHA] = &value
	}
	return w
}

func (w *world) raw(t *testing.T, kind store.Kind, id string) json.RawMessage {
	t.Helper()
	raw, err := w.store.Get(t.Context(), kind, id)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func (w *world) list(t *testing.T, kind store.Kind) []json.RawMessage {
	t.Helper()
	listed, err := w.store.List(t.Context(), kind, &w.project)
	if err != nil {
		t.Fatal(err)
	}
	return listed
}

func (w *world) projectRecord(t *testing.T) *cstore.Project {
	t.Helper()
	project, err := decoded[cstore.Project]("projects", w.raw(t, "projects", w.project))
	if err != nil {
		t.Fatal(err)
	}
	return project
}

// addMember gives a new enabled user the role in the project.
func (w *world) addMember(t *testing.T, id string, role cstore.RoleEnum) *cstore.User {
	t.Helper()
	err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
		user := jsjson.Obj("id", id, "projectId", "installation", "revision", 0, "createdAt", w.now, "updatedAt", w.now,
			"name", id, "operator", false, "enabled", true)
		if _, err := w.store.Put(ctx, "users", jsjson.MustStringify(user), 0); err != nil {
			return err
		}
		membership := jsjson.Obj("id", platform.MembershipID(w.project, id), "projectId", w.project, "revision", 0,
			"createdAt", w.now, "updatedAt", w.now, "userId", id, "role", string(role))
		_, err := w.store.Put(ctx, "memberships", jsjson.MustStringify(membership), 0)
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	user, err := w.ctx.User(t.Context(), id)
	if err != nil {
		t.Fatal(err)
	}
	return user
}

// code is the public failure category of err, "" for none.
func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

// probeAnswer is a recorded provider probe answer.
type probeAnswer struct {
	RepositoryID   string              `json:"repositoryId"`
	Repository     string              `json:"repository"`
	BranchSHA      string              `json:"branchSha"`
	CloneURL       string              `json:"cloneUrl"`
	Capabilities   cstore.Capabilities `json:"capabilities"`
	EnforcedChecks []string            `json:"enforcedChecks"`
}

func (p probeAnswer) result() *sourceport.ProbeResult {
	return &sourceport.ProbeResult{RepositoryID: p.RepositoryID, Repository: p.Repository, BranchSHA: p.BranchSHA,
		CloneURL: p.CloneURL, Capabilities: p.Capabilities, EnforcedChecks: p.EnforcedChecks}
}

// fakeSource is the provider of the tests: the recorded probe answer and snapshots by commit.
type fakeSource struct {
	sourceport.Port
	mu        sync.Mutex
	probe     *sourceport.ProbeResult
	snapshots map[string]*rt.RuntimeSnapshot
	reads     []string
	// beforeProbe runs before each probe answers, as another process would act meanwhile.
	beforeProbe  func()
	failSnapshot error
}

func (f *fakeSource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	if f.beforeProbe != nil {
		f.beforeProbe()
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	answer := *f.probe
	return &answer, nil
}

func (f *fakeSource) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.reads = append(f.reads, sha)
	if f.failSnapshot != nil {
		return nil, f.failSnapshot
	}
	snapshot, ok := f.snapshots[sha]
	if !ok {
		return nil, domain.NewError(domain.NotFound)
	}
	copied := *snapshot
	copied.Files = slices.Clone(snapshot.Files)
	return &copied, nil
}

// head moves the default branch to a new commit holding the snapshot's files with MILO.md as given ("" for
// none).
func (f *fakeSource) head(sha string, base *rt.RuntimeSnapshot, definition string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	files := []rt.RuntimeSnapshotFile{}
	for _, file := range base.Files {
		if file.Path != domain.FactoryPath {
			files = append(files, file)
		}
	}
	if definition != "" {
		content := definition
		files = append(files, rt.RuntimeSnapshotFile{Path: domain.FactoryPath, Content: &content, Digest: platform.Hash(definition),
			Encoding: rt.Utf8, Kind: rt.RuntimeSnapshotFileKindText})
	}
	f.snapshots[sha] = &rt.RuntimeSnapshot{SHA: sha, Complete: true, Files: files}
	f.probe.BranchSHA = sha
}

// keepHook is the runs feature's StoredHook over the store's redaction, as the composition passes it.
func keepHook(s *store.Store) HookKeeper {
	hooks := []rt.HookResultHook{rt.HookResultHookInstallTools, rt.HookResultHookAfterCreate, rt.BeforeRun, rt.AfterRun, rt.BeforeRemove}
	statuses := []rt.HookResultStatus{rt.HookResultStatusPassed, rt.HookResultStatusFailed, rt.HookResultStatusTimedOut}
	return func(ctx context.Context, projectID string, hook *rt.HookResult) (*cstore.HookResult, error) {
		if hook == nil || !slices.Contains(hooks, hook.Hook) || !slices.Contains(statuses, hook.Status) || hook.DurationMS < 0 {
			return nil, nil
		}
		output, err := s.Redact(ctx, projectID, hook.Output)
		if err != nil {
			return nil, err
		}
		return &cstore.HookResult{Hook: cstore.HookResultHook(hook.Hook), Status: cstore.HookResultStatus(hook.Status),
			DurationMS: float64(hook.DurationMS), Output: js.PrefixUTF16(output, 4_000)}, nil
	}
}
