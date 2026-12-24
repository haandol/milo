package profilehandler

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// baselineFixture is every baseline service call the TypeScript cases made (the recorded TypeScript behavior,
// testdata/typescript-baselines.json).
var baselineFixture = sync.OnceValues(func() (*jsjson.Object, error) {
	raw, err := os.ReadFile("testdata/typescript-baselines.json")
	if err != nil {
		return nil, err
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil, err
	}
	return value.(*jsjson.Object), nil
})

func baselineGet(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

func baselineText(value any, path ...string) string {
	s, _ := baselineGet(value, path...).(string)
	return s
}

func baselineJSON(value any) string { return string(jsjson.MustStringify(value)) }

// baselineCalls are the recorded calls of a scenario, in the order the TypeScript case made them.
func baselineCalls(t *testing.T, scenario string) []*jsjson.Object {
	t.Helper()
	fixture, err := baselineFixture()
	if err != nil {
		t.Fatal(err)
	}
	var calls []*jsjson.Object
	for _, item := range baselineGet(fixture, "calls").([]any) {
		if call := item.(*jsjson.Object); baselineText(call, "scenario") == scenario {
			calls = append(calls, call)
		}
	}
	if len(calls) == 0 {
		t.Fatalf("no recorded call of %q", scenario)
	}
	return calls
}

// baselineSource answers as the TypeScript fixture's provider did during the recorded call: its probe,
// the snapshots the call read, its pull requests and commit history. interleave runs once inside the first
// history read.
type baselineSource struct {
	sourceport.Port
	t          *testing.T
	probe      sourceport.ProbeResult
	snapshots  *jsjson.Object
	pulls      *jsjson.Object
	parents    *jsjson.Object
	interleave func()
	mu         sync.Mutex
	reads      int
}

func (s *baselineSource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	probe := s.probe
	return &probe, nil
}

func (s *baselineSource) Snapshot(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	s.mu.Lock()
	s.reads++
	s.mu.Unlock()
	value, ok := s.snapshots.Get(sha)
	if !ok {
		s.t.Errorf("a snapshot of %s the TypeScript call never read", sha)
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	var snapshot rt.RuntimeSnapshot
	if err := json.Unmarshal(jsjson.MustStringify(value), &snapshot); err != nil {
		return nil, err
	}
	return &snapshot, nil
}

func (s *baselineSource) Pull(_ context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	value, ok := s.pulls.Get(remoteID)
	if !ok {
		return nil, domain.NewError(domain.NotFound)
	}
	var pull cstore.RemotePull
	if err := json.Unmarshal(jsjson.MustStringify(value), &pull); err != nil {
		return nil, err
	}
	return &pull, nil
}

// ContainsCommit walks the recorded history as the fixture's provider does: a version without recorded
// parents has history it cannot answer.
func (s *baselineSource) ContainsCommit(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	if s.interleave != nil {
		run := s.interleave
		s.interleave = nil
		run()
	}
	seen := map[string]bool{}
	unknown := false
	for pending := []string{version}; len(pending) > 0; {
		current := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if current == commit {
			return new(true), nil
		}
		if seen[current] {
			continue
		}
		seen[current] = true
		parents, ok := s.parents.Get(current)
		if !ok {
			unknown = true
			continue
		}
		for _, parent := range parents.([]any) {
			pending = append(pending, parent.(string))
		}
	}
	if unknown {
		return nil, nil
	}
	return new(false), nil
}

// baselinePut stores a record at its recorded revision over whatever revision the store holds of it.
func baselinePut(ctx context.Context, s *store.Store, kind string, record *jsjson.Object) error {
	id, _ := record.String("id")
	revision, _ := record.Number("revision")
	expected := int64(0)
	if current, err := s.Get(ctx, store.Kind(kind), id); err != nil {
		return err
	} else if current != nil {
		object, err := storedObject(current)
		if err != nil {
			return err
		}
		stored, _ := object.Number("revision")
		expected = int64(stored)
	}
	for ; expected < int64(revision); expected++ {
		if _, err := s.Put(ctx, store.Kind(kind), jsjson.MustStringify(record), expected); err != nil {
			return err
		}
	}
	return nil
}

func baselineSaveCredentials(ctx context.Context, s *store.Store, credentials any) error {
	for _, item := range credentials.([]any) {
		project, id, token := baselineText(item, "projectId"), baselineText(item, "id"), baselineText(item, "token")
		if owner, err := s.SecretOwner(ctx, id); err == nil && owner != "" {
			continue
		}
		if err := s.SaveSecret(ctx, project, id, store.Credential{Token: token}); err != nil {
			return err
		}
	}
	return nil
}

// baselineWorld is a store of the test's own holding the records the TypeScript call started from, the
// provider as it answered, and the baseline services over them.
type baselineWorld struct {
	store      *store.Store
	ctx        *platform.Context
	source     *baselineSource
	baselines  *Baselines
	reconfirms []string
}

func newBaselineWorld(t *testing.T, call *jsjson.Object) *baselineWorld {
	t.Helper()
	fixture, err := baselineFixture()
	if err != nil {
		t.Fatal(err)
	}
	at, _ := fixture.Number("at")
	s := apitest.NewDatabase(t).Store()
	state := baselineGet(call, "state").(*jsjson.Object)
	err = s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, kind := range state.Keys() {
			for _, record := range baselineGet(state, kind).([]any) {
				if err := baselinePut(ctx, s, kind, record.(*jsjson.Object)); err != nil {
					return err
				}
			}
		}
		return baselineSaveCredentials(ctx, s, baselineGet(call, "credentials"))
	})
	if err != nil {
		t.Fatal(err)
	}
	probe := baselineGet(call, "probe").(*jsjson.Object)
	var capabilities cstore.Capabilities
	if err := json.Unmarshal(jsjson.MustStringify(baselineGet(probe, "capabilities")), &capabilities); err != nil {
		t.Fatal(err)
	}
	enforced := []string{}
	for _, name := range baselineGet(probe, "enforcedChecks").([]any) {
		enforced = append(enforced, name.(string))
	}
	source := &baselineSource{t: t, snapshots: baselineGet(call, "snapshots").(*jsjson.Object),
		pulls: baselineGet(call, "pulls").(*jsjson.Object), parents: baselineGet(call, "parents").(*jsjson.Object),
		probe: sourceport.ProbeResult{RepositoryID: baselineText(probe, "repositoryId"), Repository: baselineText(probe, "repository"),
			BranchSHA: baselineText(probe, "branchSha"), CloneURL: baselineText(probe, "cloneUrl"), Capabilities: capabilities,
			EnforcedChecks: enforced}}
	if interleaved, ok := baselineGet(call, "interleaved").(*jsjson.Object); ok {
		// What the TypeScript case committed while the call read the provider.
		source.interleave = func() {
			err := s.Atomic(context.Background(), func(ctx context.Context) error {
				for _, item := range baselineGet(interleaved, "records").([]any) {
					if err := baselinePut(ctx, s, baselineText(item, "kind"), baselineGet(item, "record").(*jsjson.Object)); err != nil {
						return err
					}
				}
				return baselineSaveCredentials(ctx, s, baselineGet(interleaved, "credentials"))
			})
			if err != nil {
				t.Error(err)
			}
		}
	}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Source: source, Now: func() int64 { return int64(at) }})
	if err != nil {
		t.Fatal(err)
	}
	w := &baselineWorld{store: s, ctx: c, source: source}
	w.baselines = NewBaselines(c, BaselinePorts{
		ReconfirmMeaning: func(_ context.Context, projectID, actorID string) error {
			w.reconfirms = append(w.reconfirms, projectID+" "+actorID)
			return nil
		},
		LatestAdoption: func(ctx context.Context, projectID string) (*jsjson.Object, error) {
			return baselineLatestAdoption(ctx, c.Store, projectID)
		},
	})
	return w
}

// baselineLatestAdoption stands in for the requests feature's rule: the latest updated, then latest created,
// of the models an owner adopted.
func baselineLatestAdoption(ctx context.Context, s platform.StateStore, projectID string) (*jsjson.Object, error) {
	records, err := s.List(ctx, "ontologies", &projectID)
	if err != nil {
		return nil, err
	}
	var latest *jsjson.Object
	var latestUpdated, latestCreated float64
	for _, raw := range records {
		model, err := decoded[cstore.Ontology]("ontologies", raw)
		if err != nil {
			return nil, err
		}
		if model.Status != cstore.OntologyStatusAdopted || textOf(model.AdoptedBy) == "" {
			continue
		}
		if latest == nil || model.UpdatedAt > latestUpdated || (model.UpdatedAt == latestUpdated && model.CreatedAt > latestCreated) {
			if latest, err = storedObject(raw); err != nil {
				return nil, err
			}
			latestUpdated, latestCreated = model.UpdatedAt, model.CreatedAt
		}
	}
	return latest, nil
}

func (w *baselineWorld) actor(t *testing.T, call *jsjson.Object) *cstore.User {
	t.Helper()
	raw, err := w.store.Get(t.Context(), "users", baselineText(call, "actor"))
	if err != nil || raw == nil {
		t.Fatalf("actor: %v", err)
	}
	user, err := decoded[cstore.User]("users", raw)
	if err != nil {
		t.Fatal(err)
	}
	return user
}

// perform makes the recorded call on the Go services.
func (w *baselineWorld) perform(t *testing.T, call *jsjson.Object) (json.RawMessage, error) {
	t.Helper()
	actor := w.actor(t, call)
	project, id := baselineText(call, "projectId"), baselineText(call, "id")
	revision, _ := call.Number("revision")
	switch baselineText(call, "method") {
	case "adopt":
		return w.baselines.Adopt(t.Context(), actor, project, id, int64(revision))
	case "renewAfterMerge":
		return w.baselines.RenewAfterMerge(t.Context(), actor, project, id)
	case "adoptOntology":
		mode := OntologyAdopted
		if baselineText(call, "mode") == string(OntologyRelocation) {
			mode = OntologyRelocation
		}
		return w.baselines.AdoptOntology(t.Context(), actor, project, id, int64(revision), mode)
	}
	t.Fatalf("method %q", baselineText(call, "method"))
	return nil, nil
}

func baselineSorted(records []any) []string {
	texts := make([]string, len(records))
	for i, record := range records {
		texts[i] = baselineJSON(record)
	}
	slices.Sort(texts)
	return texts
}

// replay makes the call and compares its outcome, the baselines, projects and business models it left and
// its own audit entries with the TypeScript server's, byte for byte.
func (w *baselineWorld) replay(t *testing.T, call *jsjson.Object) {
	t.Helper()
	result, err := w.perform(t, call)
	outcome := baselineGet(call, "outcome").(*jsjson.Object)
	if code, failed := outcome.String("error"); failed {
		var public *domain.Error
		if !errors.As(err, &public) || string(public.Code) != code {
			t.Fatalf("outcome %v, TypeScript %s", err, code)
		}
	} else {
		if err != nil {
			t.Fatalf("outcome %v, TypeScript %s", err, baselineJSON(baselineGet(outcome, "result")))
		}
		want := baselineGet(outcome, "result")
		got := "null"
		if result != nil {
			parsed, err := jsjson.ParseBytes(result)
			if err != nil {
				t.Fatal(err)
			}
			got = baselineJSON(parsed)
		}
		if got != baselineJSON(want) {
			t.Fatalf("result:\n got  %s\n want %s", got, baselineJSON(want))
		}
	}
	after := baselineGet(call, "after").(*jsjson.Object)
	for _, kind := range after.Keys() {
		raws, err := w.store.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		records := make([]any, len(raws))
		for i, raw := range raws {
			if records[i], err = jsjson.ParseBytes(raw); err != nil {
				t.Fatal(err)
			}
		}
		got, want := baselineSorted(records), baselineSorted(baselineGet(after, kind).([]any))
		if !slices.Equal(got, want) {
			t.Errorf("%s after the call:\n got  %v\n want %v", kind, got, want)
		}
	}
	var want []string
	for _, entry := range baselineGet(call, "audit").([]any) {
		if action := baselineText(entry, "action"); strings.HasPrefix(action, "baseline.") || strings.HasPrefix(action, "ontology.") {
			at, _ := entry.(*jsjson.Object).Number("at")
			want = append(want, strings.Join([]string{baselineText(entry, "projectId"), baselineText(entry, "actorId"), action,
				baselineText(entry, "targetId"), jsjson.FormatNumber(at)}, " "))
		}
	}
	var got []string
	for _, project := range baselineGet(after, "projects").([]any) {
		id := baselineText(project, "id")
		entries, err := w.store.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			got = append(got, strings.Join([]string{id, entry.ActorID, entry.Action, entry.TargetID, jsjson.FormatNumber(float64(entry.At))}, " "))
		}
	}
	if !slices.Equal(got, want) {
		t.Errorf("audit:\n got  %v\n want %v", got, want)
	}
	reconfirmed := baselineText(call, "method") == "adoptOntology" && baselineGet(outcome, "result") != nil && !outcome.Has("error")
	if (len(w.reconfirms) == 1) != reconfirmed || len(w.reconfirms) > 1 {
		t.Errorf("meaning reconfirmations %v", w.reconfirms)
	}
}

// replayScenario replays every recorded call of a TypeScript case, each on the records it started from.
func replayScenario(t *testing.T, scenario string) {
	t.Helper()
	for _, call := range baselineCalls(t, scenario) {
		newBaselineWorld(t, call).replay(t, call)
	}
}

// tests/baseline-adoption.test.ts: "adopts exactly the reviewed tree and records added and removed file
// coverage".
func TestBaselineAdoptsExactlyTheReviewedTree(t *testing.T) {
	call := baselineCalls(t, "adopts exactly the reviewed tree")[0]
	w := newBaselineWorld(t, call)
	w.replay(t, call)
	revisions, err := w.store.Revisions(t.Context(), "baselines", baselineText(call, "id"), baselineText(call, "projectId"), 0, 10)
	if err != nil || len(revisions) <= 1 {
		t.Fatalf("revisions %d: %v", len(revisions), err)
	}
}

// tests/baseline-adoption.test.ts: "rejects %s outside the reviewed initialization tree".
func TestBaselineRejectsTreesOutsideTheReviewedInitialization(t *testing.T) {
	for _, kind := range []string{"add", "change", "remove", "mode", "incomplete"} {
		t.Run(kind, func(t *testing.T) { replayScenario(t, "rejects "+kind+" outside the reviewed initialization tree") })
	}
}

// tests/baseline-adoption.test.ts: "preserves the full inventory when a %s candidate cannot be adopted" and
// "keeps a model unknown verdict on a source-excluded file visible with both reasons" (the adoption refusal).
func TestBaselineRefusesIncompleteCandidates(t *testing.T) {
	for _, kind := range []string{"missing", "unknown", "conflict"} {
		t.Run(kind, func(t *testing.T) { replayScenario(t, "refuses a "+kind+" candidate") })
	}
}

// tests/baseline-adoption.test.ts: "drops changes that keep files as they are so the unchanged import is
// adopted explicitly".
func TestBaselineAdoptsAnUnchangedImportAtItsOwnVersion(t *testing.T) {
	replayScenario(t, "adopts an unchanged import at its own version")
}

// tests/baseline-adoption.test.ts: "rejects adopting a changed candidate before publication and while its PR
// is open", and "keeps the baseline run linked to its baseline after the initialization PR is published" (no
// automatic renewal of a published candidate).
func TestBaselineRefusesAChangedCandidateBeforeItsMerge(t *testing.T) {
	replayScenario(t, "refuses a changed candidate before publication and while its PR is open")
}

// tests/baseline-adoption.test.ts: "marks an earlier adoption of the same version stale and every adoption
// stale after the branch moves" (the adoption's part).
func TestBaselineMarksAnEarlierAdoptionStale(t *testing.T) {
	replayScenario(t, "marks an earlier adoption of the same version stale")
}

// tests/baseline-adoption-boundaries.test.ts: "rejects adopting an earlier revision of the candidate and
// changes nothing" and "rejects adopting an unchanged candidate once the branch moved past its version".
func TestBaselineAdoptionIsBoundToTheReviewedRevisionAndVersion(t *testing.T) {
	replayScenario(t, "rejects adopting an earlier revision of the candidate")
	replayScenario(t, "rejects adopting an unchanged candidate once the branch moved past its version")
}

// Only an administrator adopts a baseline; a contributor is forbidden and nothing changes.
func TestBaselineLetsNoContributorAdopt(t *testing.T) {
	replayScenario(t, "lets no contributor adopt a baseline")
}

// tests/bounded-context-ontology.test.ts: "records responsibilities, ... the exact adopted model" (a viewer is
// refused and the baseline unchanged; the owner's adoption) .
func TestBaselineAdoptsAReviewedBusinessModel(t *testing.T) {
	replayScenario(t, "adopts a reviewed business model")
}

// tests/bounded-context-ontology.test.ts: "keeps %s incomplete and preserves the previous adopted model and
// reviewed revision" (the adoption refusal).
func TestBaselineRefusesAnIncompleteBusinessModel(t *testing.T) {
	for _, failure := range []string{"concept-only", "missing-rule-step", "unknown-flow"} {
		t.Run(failure, func(t *testing.T) { replayScenario(t, "refuses a "+failure+" model") })
	}
}

// tests/bounded-context-ontology.test.ts: "compares a new source with the historical model and records %s
// without replacing the old adoption": a relocation renews the latest adoption, a meaning change needs its
// owner, and the earlier model can no longer be adopted.
func TestBaselineAdoptsARelocationOrMeaningOfANewSource(t *testing.T) {
	for _, kind := range []string{"relocation", "meaning"} {
		t.Run(kind, func(t *testing.T) { replayScenario(t, "adopts a "+kind+" of a new source") })
	}
}

// tests/business-feedback-loop.test.ts: "does not let an automatic relocation replace a meaning adopted while
// the renewal was being checked".
func TestBaselineRefusesARelocationOnceItsBaselineHasAModel(t *testing.T) {
	replayScenario(t, "refuses a relocation once its baseline has a model")
}

// tests/bounded-context-ontology.test.ts: "preserves a running task input when another model is adopted and
// rejects adoption after ontology is disabled" (the refusal).
func TestBaselineRefusesAModelAfterOntologyIsDisabled(t *testing.T) {
	replayScenario(t, "refuses adoption after ontology is disabled")
}

// tests/business-feedback-loop.test.ts: "baseline renewal after merged Milo changes", each case's renewal
// calls whose recorded outcome holds (the others are in TestBaselineRenewsOverOtherCommitsThatLeaveReviewedDocumentsAlone).
func TestBaselineRenewsAfterMergedMiloChanges(t *testing.T) {
	for _, scenario := range []string{
		"renews the adopted tree plus the merged Milo change",
		"renews once for two merged Milo PRs on disjoint paths",
		"renews for each of three Milo PRs merged one after another on the same file",
		"renews for a Milo PR merged after an administrator adopted a human edit",
		"leaves a fresh candidate with a change for an administrator",
		"leaves a fresh candidate with a conflict for an administrator",
		"leaves a fresh candidate with a unknown for an administrator",
		"waits when the previous baseline has no administrator adoption",
		"waits after a profile with other harness instructions was activated",
		"waits after the repository was reconnected",
		"renews on top of a baseline adopted through a merged initialization PR",
	} {
		t.Run(scenario, func(t *testing.T) { replayScenario(t, scenario) })
	}
}

// tests/business-feedback-loop.test.ts: "waits for an administrator when %s while the renewal read the
// provider": the invalidation committed during the history read ends the renewal as a conflict and nothing of
// it is written.
func TestBaselineRenewalEndsWhenItsAdoptionIsInvalidatedMeanwhile(t *testing.T) {
	for _, scenario := range []string{
		"waits when a profile with other harness instructions was activated while the renewal read the provider",
		"waits when the repository was reconnected while the renewal read the provider",
	} {
		t.Run(scenario, func(t *testing.T) { replayScenario(t, scenario) })
	}
}

// tests/business-feedback-loop.test.ts: "remembers that a candidate waits for an administrator instead of
// re-reading the source on every pass", for a version in which a person added a decision document.
func TestBaselineRemembersAWaitingCandidate(t *testing.T) {
	recorded := baselineCalls(t, "waits when the merge contains other changes")[0]
	call := derivedCall(t, recorded, map[string]string{"docs/outside.md": "docs/adr/outside.md"})
	w := assertWaits(t, call)
	reads := w.source.reads
	for range 10 {
		if result, err := w.perform(t, call); result != nil || err != nil {
			t.Fatalf("again: %s %v", result, err)
		}
	}
	if w.source.reads != reads {
		t.Fatalf("read the source %d more times", w.source.reads-reads)
	}
}

// Concurrent renewals of one project judge it at most once each and never adopt twice.
func TestBaselineConcurrentRenewalsAdoptOnce(t *testing.T) {
	call := baselineCalls(t, "renews the adopted tree plus the merged Milo change")[0]
	w := newBaselineWorld(t, call)
	actor := w.actor(t, call)
	var wg sync.WaitGroup
	results := make([]error, 4)
	adopted := make([]bool, 4)
	for i := range results {
		wg.Go(func() {
			result, err := w.baselines.RenewAfterMerge(context.Background(), actor, baselineText(call, "projectId"), baselineText(call, "id"))
			results[i], adopted[i] = err, result != nil
		})
	}
	wg.Wait()
	count := 0
	for i, err := range results {
		var public *domain.Error
		if err != nil && (!errors.As(err, &public) || public.Code != domain.Conflict) {
			t.Fatalf("renewal %d: %v", i, err)
		}
		if adopted[i] {
			count++
		}
	}
	if count != 1 {
		t.Fatalf("%d renewals adopted", count)
	}
	entries, err := w.store.History(t.Context(), baselineText(call, "projectId"), 0, store.PageSize)
	if err != nil || len(entries) != 1 || entries[0].Action != "baseline.renewed" {
		t.Fatalf("audit %+v: %v", entries, err)
	}
}
