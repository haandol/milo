package profilehandler

import (
	"context"
	"encoding/json"
	"math"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// fakeProjects stands in for the projects feature: Profile stores a candidate as an administrator's revision
// does, the hold and the batch pull requests are what the test sets.
type fakeProjects struct {
	ctx        *platform.Context
	mu         sync.Mutex
	hold       string
	holdErr    error
	holds      []HeldDefinition
	pulls      []string
	profileErr error
	stored     []json.RawMessage
}

func (p *fakeProjects) Profile(ctx context.Context, actor *cstore.User, projectID string, candidate *jsjson.Object, expected int64,
	alongside func(ctx context.Context, profile json.RawMessage) error) (json.RawMessage, error) {
	if p.profileErr != nil {
		return nil, p.profileErr
	}
	parsed, issues := ParseCandidate(candidate)
	if issues != nil {
		return nil, domain.NewError(domain.InvalidInput)
	}
	if err := AssertNoExtensions(stringsOf(at(parsed, "extensions"))); err != nil {
		return nil, err
	}
	workflow, err := ValidatedWorkflow(parsed)
	if err != nil {
		return nil, err
	}
	workflowValue, err := jsonValue(workflow)
	if err != nil {
		return nil, err
	}
	var saved json.RawMessage
	err = p.ctx.Write(ctx, actor.ID, projectID, "profile.created", projectID, func(ctx context.Context) error {
		project, err := p.ctx.Project(ctx, actor.ID, projectID, cstore.Admin)
		if err != nil {
			return err
		}
		if int64(project.Revision) != expected {
			return domain.NewError(domain.Conflict)
		}
		if err := AssertCandidateContent(ctx, p.ctx, projectID, parsed); err != nil {
			return err
		}
		entity, err := p.ctx.Entity(projectID, "")
		if err != nil {
			return err
		}
		record := entity.Object()
		for _, key := range parsed.Keys() {
			value, _ := parsed.Get(key)
			record.Set(key, value)
		}
		record.Set("workflow", workflowValue).Set("compatible", true).Set("validated", true)
		if saved, err = p.ctx.Store.Put(ctx, "profiles", jsjson.MustStringify(record), 0); err != nil {
			return err
		}
		return alongside(ctx, saved)
	})
	if err != nil {
		return nil, err
	}
	p.mu.Lock()
	p.stored = append(p.stored, saved)
	p.mu.Unlock()
	return saved, nil
}

func (p *fakeProjects) DefinitionHold(_ context.Context, _ string, definition HeldDefinition) (string, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	p.holds = append(p.holds, definition)
	return p.hold, p.holdErr
}

func (p *fakeProjects) BatchPullsToRead(context.Context, string) ([]string, error) {
	return p.pulls, nil
}

func stringsOf(value any) []string {
	var result []string
	for _, item := range asList(value) {
		s, _ := item.(string)
		result = append(result, s)
	}
	return result
}

// fakeDelivery records the pull requests it read again.
type fakeDelivery struct {
	read []string
	err  error
}

func (d *fakeDelivery) Refresh(_ context.Context, _ *cstore.User, _ string, pullID string) error {
	d.read = append(d.read, pullID)
	return d.err
}

// fakeLoop records the factory loop observations of each pass.
type fakeLoop struct {
	mu    sync.Mutex
	calls []loopCall
}

type loopCall struct {
	project string
	source  bool
	before  *ReadBefore
}

func (l *fakeLoop) Observe(_ context.Context, _ *cstore.User, projectID string, shared *SharedReads, readBefore *ReadBefore) (json.RawMessage, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.calls = append(l.calls, loopCall{project: projectID, source: shared.Source() != nil, before: readBefore})
	return nil, nil
}

// observation is a recorded observation case.
func observation(t *testing.T, name string) *jsjson.Object {
	t.Helper()
	for _, item := range at(recorded(t), "observations").([]any) {
		if text(item, "name") == name {
			return item.(*jsjson.Object)
		}
	}
	t.Fatalf("no observation %q", name)
	return nil
}

type definitionsWorld struct {
	*world
	projects    *fakeProjects
	delivery    *fakeDelivery
	loop        *fakeLoop
	definitions *FactoryDefinitions
}

func newDefinitionsWorld(t *testing.T, name string) *definitionsWorld {
	t.Helper()
	w := newWorld(t, observation(t, name))
	d := &definitionsWorld{world: w, projects: &fakeProjects{ctx: w.ctx}, delivery: &fakeDelivery{}, loop: &fakeLoop{}}
	d.definitions = NewFactoryDefinitions(w.ctx, d.projects, d.delivery, d.loop)
	return d
}

func (d *definitionsWorld) record(t *testing.T) json.RawMessage {
	return d.raw(t, "factoryDefinitions", FactoryDefinitionRecordID(d.project))
}

// masked is a record with its profileId written as <profile>, for a candidate whose id is random.
func masked(t *testing.T, raw json.RawMessage) string {
	t.Helper()
	object, err := storedObject(raw)
	if err != nil {
		t.Fatal(err)
	}
	if id, ok := object.String("profileId"); ok && id != "" {
		object.Set("profileId", "<profile>")
	}
	return asJSON(object)
}

// pollFloor is the polling interval's lower bound since the contract change that raised it from 10 to 60 seconds
// (docs/adr/projects/profile/0001-profile.md).
const pollFloor = 60_000.0

// raisedPollFloor is a recorded observation as the raised floor changes it: the TypeScript server recorded it
// under the earlier bound, so an interval it moved up to that bound — its applied interval and the move it
// reported — now moves up to this one. No recorded definition writes an interval between the two bounds.
func raisedPollFloor(record *jsjson.Object) *jsjson.Object {
	record = record.Clone()
	if operations, ok := record.Object("operations"); ok {
		if interval, ok := operations.Number("pollIntervalMs"); ok {
			record.Set("operations", operations.Clone().Set("pollIntervalMs", max(interval, pollFloor)))
		}
	}
	if list, ok := at(record, "adjusted").([]any); ok {
		raised := make([]any, len(list))
		for i, item := range list {
			raised[i] = item
			if entry, ok := item.(*jsjson.Object); ok && text(entry, "key") == "polling.interval_ms" {
				value, _ := entry.Number("value")
				raised[i] = entry.Clone().Set("value", max(value, pollFloor))
			}
		}
		record.Set("adjusted", raised)
	}
	return record
}

// tests/factory-definition.test.ts and tests/factory-definition-adoption.test.ts: what one observation of
// MILO.md records — no definition, a file that is no text, one that does not parse, operational settings
// applied without a candidate, a Symphony file's ignored keys and moved numbers, a new candidate, a candidate
// the profile schema refuses, and one that would reference an extension — byte for byte as the TypeScript
// server recorded it (a new candidate's random id aside).
func TestRecordsEachObservationAsTypeScript(t *testing.T) {
	for _, item := range at(recorded(t), "observations").([]any) {
		c := item.(*jsjson.Object)
		name := text(c, "name")
		t.Run(name, func(t *testing.T) {
			d := newDefinitionsWorld(t, name)
			got, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
			if err != nil {
				t.Fatal(err)
			}
			want := jsjson.MustStringify(raisedPollFloor(at(c, "record").(*jsjson.Object)))
			if masked(t, got) != masked(t, want) {
				t.Fatalf("record:\n got  %s\n want %s", got, want)
			}
			if string(d.record(t)) != string(got) {
				t.Fatal("the answer is not the stored record")
			}
			if profiles := len(d.list(t, "profiles")); profiles != len(asList(at(c, "profiles"))) {
				t.Fatalf("%d profiles, TypeScript %d", profiles, len(asList(at(c, "profiles"))))
			}
		})
	}
}

// tests/factory-definition.test.ts: "turns a new definition into a candidate only, which applies after an
// administrator activates it" and "does not propose the same content twice": the candidate is stored in the
// record's transaction, the project keeps its profile, and the same content at a later commit names the same
// candidate.
func TestProposesACandidateOnceAndKeepsTheActiveProfile(t *testing.T) {
	d := newDefinitionsWorld(t, "a new body")
	before := d.projectRecord(t).ProfileID
	first, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	proposed, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", first)
	if proposed.Status != cstore.FactoryDefinitionRecordStatusProposed || proposed.ProfileID == nil || len(d.projects.stored) != 1 {
		t.Fatalf("first: %s", first)
	}
	if d.projectRecord(t).ProfileID != before {
		t.Fatal("the candidate became active")
	}
	snapshot := d.source.snapshots[d.source.probe.BranchSHA]
	definition := ""
	for _, file := range snapshot.Files {
		if file.Path == domain.FactoryPath {
			definition = *file.Content
		}
	}
	d.source.head(strings.Repeat("c", 40), snapshot, definition)
	second, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	again, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", second)
	if again.Status != cstore.Unchanged || again.ProfileID == nil || *again.ProfileID != *proposed.ProfileID || len(d.projects.stored) != 1 {
		t.Fatalf("second: %s", second)
	}
}

// tests/factory-definition.test.ts: "reads a branch only once per commit" — the same commit under the same
// active profile answers the record as it is without reading the snapshot.
func TestReadsABranchOnlyOncePerCommit(t *testing.T) {
	d := newDefinitionsWorld(t, "operational settings only")
	first, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	second, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil || string(second) != string(first) || len(d.source.reads) != 1 {
		t.Fatalf("second: %s %v, %d reads", second, err, len(d.source.reads))
	}
}

// A definition an improvement batch changed becomes no candidate: it is recorded held with its reason after
// the batches' pull requests were read, and its digest is kept; a pull request that cannot be read records
// nothing.
func TestHoldsADefinitionAnImprovementBatchChanged(t *testing.T) {
	d := newDefinitionsWorld(t, "a new body")
	d.projects.pulls = []string{"pull-1"}
	d.delivery.err = domain.NewError(domain.ProviderUnavailable)
	if _, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil); code(err) != domain.ProviderUnavailable || d.record(t) != nil {
		t.Fatalf("unread pull: %v %s", err, d.record(t))
	}
	d.delivery.err = nil
	d.projects.hold = "held for the batch"
	raw, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	record, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
	if record.Status != cstore.Held || strings.Join(record.Problems, "|") != "held for the batch" || record.ProfileID != nil ||
		len(record.HeldDigests) != 1 || record.HeldDigests[0] != *record.Digest || len(d.projects.stored) != 0 {
		t.Fatalf("held: %s", raw)
	}
	if strings.Join(d.delivery.read, ",") != "pull-1,pull-1" {
		t.Fatalf("read: %v", d.delivery.read)
	}
	hold := d.projects.holds[len(d.projects.holds)-1]
	if hold.Digest != *record.Digest || hold.ProfileID != nil || *hold.BranchDigest != hold.Digest || hold.ContentDigest == nil {
		t.Fatalf("hold judged: %+v", hold)
	}
	// Once no batch holds it, the same commit is read again and proposed.
	d.projects.hold = ""
	again, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	proposed, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", again)
	if proposed.Status != cstore.FactoryDefinitionRecordStatusProposed || strings.Join(proposed.HeldDigests, ",") != *record.Digest {
		t.Fatalf("released: %s", again)
	}
}

// tests/factory-definition.test.ts: "two processes reading one project's definition at once" — a read that
// lands after another process recorded the definition writes nothing and fails with conflict, leaving the
// other record and its operational settings as they are.
func TestKeepsTheRecordAnotherProcessWroteWhenALateReadLands(t *testing.T) {
	d := newDefinitionsWorld(t, "operational settings only")
	other := NewFactoryDefinitions(d.ctx, d.projects, d.delivery, d.loop)
	var written json.RawMessage
	d.source.beforeProbe = func() {
		d.source.beforeProbe = nil
		var err error
		if written, err = other.Observe(context.Background(), d.actor, d.project, nil); err != nil {
			t.Error(err)
		}
	}
	if _, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil); code(err) != domain.Conflict {
		t.Fatalf("late read: %v", err)
	}
	if string(d.record(t)) != string(written) {
		t.Fatalf("record: %s", d.record(t))
	}
}

// tests/factory-definition.test.ts: "does not record a race as an invalid definition" — a conflict of the
// candidate's write records nothing, so the same commit is read again; a refusal of its validation is the
// definition's and is recorded with the reason.
func TestRecordsAValidationRefusalButNotARace(t *testing.T) {
	d := newDefinitionsWorld(t, "a new body")
	d.projects.profileErr = domain.NewError(domain.Conflict)
	if _, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil); code(err) != domain.Conflict || d.record(t) != nil {
		t.Fatalf("race: %v", err)
	}
	d.projects.profileErr = ExtensionsRefused{}
	raw, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	record, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
	if record.Status != cstore.FactoryDefinitionRecordStatusInvalid ||
		strings.Join(record.Problems, "") != "프로파일 검증을 통과하지 못했습니다 (not_ready)." || record.ProfileID != nil {
		t.Fatalf("refused: %s", raw)
	}
}

// tests/factory-definition-adoption.test.ts: "records a definition a stale reference-bound workflow keeps from
// becoming a candidate, with its reason".
func TestRecordsADefinitionAStaleReferenceBoundWorkflowKeepsFromBecomingACandidate(t *testing.T) {
	d := newDefinitionsWorld(t, "a new body")
	project := d.projectRecord(t)
	err := d.store.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := d.store.Require(ctx, "profiles", project.ProfileID)
		if err != nil {
			return err
		}
		profile, _ := storedObject(raw)
		workflow, _ := profile.Object("workflow")
		references := jsjson.Obj("baseline", jsjson.Obj("id", "baseline-gone", "revision", 1.0, "sourceSha", strings.Repeat("a", 40)),
			"adrs", []any{}, "contextIds", []any{}, "ruleIds", []any{}, "decisions", []any{})
		revision, _ := profile.Number("revision")
		_, err = d.store.Put(ctx, "profiles", jsjson.MustStringify(profile.Clone().Set("workflow", workflow.Clone().Set("references", references))), int64(revision))
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	raw, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	record, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
	if record.Status != cstore.FactoryDefinitionRecordStatusInvalid || strings.Join(record.Problems, "") != staleWorkflowProblem ||
		len(d.projects.stored) != 0 {
		t.Fatalf("stale: %s", raw)
	}
	// It lasts: the same commit is not read again.
	if again, err := d.definitions.Observe(t.Context(), d.actor, d.project, nil); err != nil || string(again) != string(raw) || len(d.source.reads) != 1 {
		t.Fatalf("again: %s %v", again, err)
	}
}

// uiTestFront is a UI test key of a definition, which an administrator adopts like any other setting.
const uiTestFront = "uiTest:\n  seed: [node, seed.mjs]\n  accounts:\n    member:\n      username: member@example.test\n" +
	"      password: local-only-pass\n  login:\n    route: /login\n    username: { by: name, name: Email }\n" +
	"    password: { by: name, name: Password }\n    submit: { by: role, role: button, name: Sign in }\n"

// withUITest moves the default branch to a commit whose MILO.md is the recorded one with the UI test key added.
func (d *definitionsWorld) withUITest(t *testing.T) {
	t.Helper()
	snapshot := d.source.snapshots[d.source.probe.BranchSHA]
	definition := ""
	for _, file := range snapshot.Files {
		if file.Path == domain.FactoryPath {
			definition = *file.Content
		}
	}
	if !strings.HasSuffix(definition, "\n---\n") {
		t.Fatalf("recorded definition %q", definition)
	}
	d.source.head(strings.Repeat("d", 40), snapshot, strings.TrimSuffix(definition, "---\n")+uiTestFront+"---\n")
}

// A definition that adds only a UI test over an active profile with a preview proposes a candidate holding it,
// the operational settings applied as they were; over one without a preview the candidate is refused with the
// UI test named, nothing is stored and the active profile stays.
func TestProposesAUITestOnlyOverAPreviewItsAppStartsFrom(t *testing.T) {
	t.Parallel()
	const name = "operational settings only"
	operations := asJSON(at(raisedPollFloor(at(observation(t, name), "record").(*jsjson.Object)), "operations"))

	bare := newDefinitionsWorld(t, name)
	bare.withUITest(t)
	active := bare.projectRecord(t).ProfileID
	raw, err := bare.definitions.Observe(t.Context(), bare.actor, bare.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	refused, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
	if refused.Status != cstore.FactoryDefinitionRecordStatusInvalid || refused.ProfileID != nil || len(bare.projects.stored) != 0 ||
		strings.Join(refused.Problems, "|") != "프로파일 후보 factory.uiTest: "+CandidateUITestWithoutPreview {
		t.Fatalf("without a preview: %s", raw)
	}
	if bare.projectRecord(t).ProfileID != active || len(bare.list(t, "profiles")) != 1 {
		t.Fatal("a refused candidate changed the profiles")
	}

	d := newDefinitionsWorld(t, name)
	project := d.projectRecord(t)
	preview := jsjson.Obj("command", []any{"node", "app.mjs"}, "port", 4100.0, "routes", []any{"/login"})
	err = d.store.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := d.store.Require(ctx, "profiles", project.ProfileID)
		if err != nil {
			return err
		}
		profile, _ := storedObject(raw)
		revision, _ := profile.Number("revision")
		_, err = d.store.Put(ctx, "profiles", jsjson.MustStringify(profile.Clone().Set("factory", jsjson.Obj("preview", preview))), int64(revision))
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	d.withUITest(t)
	raw, err = d.definitions.Observe(t.Context(), d.actor, d.project, nil)
	if err != nil {
		t.Fatal(err)
	}
	proposed, _ := decoded[cstore.FactoryDefinitionRecord]("factoryDefinitions", raw)
	if proposed.Status != cstore.FactoryDefinitionRecordStatusProposed || proposed.ProfileID == nil || len(d.projects.stored) != 1 {
		t.Fatalf("over a preview: %s", raw)
	}
	if got := asJSON(at(must(storedObject(raw)), "operations")); got != operations {
		t.Errorf("operations %s, want %s", got, operations)
	}
	if d.projectRecord(t).ProfileID != project.ProfileID {
		t.Fatal("the candidate became active")
	}
	candidate, _ := decoded[cstore.Profile]("profiles", d.raw(t, "profiles", *proposed.ProfileID))
	if candidate.Factory == nil || candidate.Factory.Preview == nil || candidate.Factory.UITest == nil ||
		candidate.Factory.UITest.Login == nil || candidate.Factory.UITest.Login.Route != "/login" {
		t.Fatalf("candidate factory %+v", candidate.Factory)
	}
	if member, ok := candidate.Factory.UITest.Accounts.Get("member"); !ok || member.Username != "member@example.test" ||
		member.Password != "local-only-pass" || strings.Join(candidate.Factory.UITest.Seed, " ") != "node seed.mjs" {
		t.Fatalf("candidate UI test %+v", candidate.Factory.UITest)
	}
}

func must[T any](value T, err error) T {
	if err != nil {
		panic(err)
	}
	return value
}

// Every active project with a human administrator is observed at most once a minute, the factory loop's
// definition beside the product's with the pass's source read and its record as read before; a failed
// product observation leaves the loop's to run, and no observation starts at or after the bound.
func TestObservesEveryActiveProjectAtMostOnceAMinute(t *testing.T) {
	d := newDefinitionsWorld(t, "absent")
	if err := d.definitions.ObserveAll(t.Context(), float64(d.now)); err != nil || d.record(t) != nil || len(d.loop.calls) != 0 {
		t.Fatalf("bounded pass observed: %v", err)
	}
	if err := d.definitions.ObserveAll(t.Context(), math.Inf(1)); err != nil {
		t.Fatal(err)
	}
	if d.record(t) == nil || len(d.loop.calls) != 1 || !d.loop.calls[0].source || d.loop.calls[0].before == nil ||
		d.loop.calls[0].before.Record != nil {
		t.Fatalf("first pass: %+v", d.loop.calls)
	}
	d.now += observeMS - 1
	if err := d.definitions.ObserveAll(t.Context(), math.Inf(1)); err != nil || len(d.loop.calls) != 1 {
		t.Fatalf("within a minute: %v %d", err, len(d.loop.calls))
	}
	d.now += 2
	d.source.failSnapshot = domain.NewError(domain.ProviderUnavailable)
	d.source.head(strings.Repeat("d", 40), d.source.snapshots[d.source.probe.BranchSHA], "")
	before := d.record(t)
	if err := d.definitions.ObserveAll(t.Context(), math.Inf(1)); err != nil || len(d.loop.calls) != 2 || string(d.record(t)) != string(before) {
		t.Fatalf("failed product observation: %v %d", err, len(d.loop.calls))
	}
}

func TestSkipsProjectsThatAreNotActiveOrHaveNoHumanAdministrator(t *testing.T) {
	d := newDefinitionsWorld(t, "absent")
	err := d.store.Atomic(t.Context(), func(ctx context.Context) error {
		raw, err := d.store.Require(ctx, "projects", d.project)
		if err != nil {
			return err
		}
		project, _ := storedObject(raw)
		revision, _ := project.Number("revision")
		_, err = d.store.Put(ctx, "projects", jsjson.MustStringify(project.Clone().Set("status", "paused")), int64(revision))
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := d.definitions.ObserveAll(t.Context(), math.Inf(1)); err != nil || d.record(t) != nil || len(d.loop.calls) != 0 {
		t.Fatalf("paused project observed: %v", err)
	}
}

// The record ids are the TypeScript server's.
func TestNamesTheDefinitionRecordsAsTypeScript(t *testing.T) {
	c := observation(t, "absent")
	if id := text(c, "record", "id"); FactoryDefinitionRecordID(text(c, "project")) != id {
		t.Fatalf("record id %s", id)
	}
	if FactoryLoopRecordID("p") == FactoryDefinitionRecordID("p") || len(FactoryLoopRecordID("p")) != 32 {
		t.Fatal("loop record id")
	}
}
