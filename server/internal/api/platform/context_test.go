package platform

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"reflect"
	"regexp"
	"strings"
	"sync"
	"testing"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runcost"
	metrics "github.com/haandol/milo/server/internal/domain/telemetry"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// memoryStore is the part of the canonical store the context uses, in memory. Unused methods panic.
type memoryStore struct {
	StateStore
	mu     sync.Mutex
	docs   map[string]json.RawMessage
	puts   []written
	audits []string
	lists  int
	owner  string
	redact func(string) string
}

type written struct {
	kind  store.Kind
	value string
}

func newMemoryStore() *memoryStore {
	return &memoryStore{docs: map[string]json.RawMessage{}, owner: "p-1",
		redact: func(text string) string { return strings.ReplaceAll(text, "sk-live-123", "[REDACTED]") }}
}

func docKey(kind store.Kind, id string) string { return string(kind) + "\x00" + id }

func (m *memoryStore) add(kind store.Kind, value any) {
	raw := jsjson.MustStringify(value)
	object, _ := jsjson.ParseBytes(raw)
	id, _ := object.(*jsjson.Object).String("id")
	m.docs[docKey(kind, id)] = raw
}

func (m *memoryStore) Get(_ context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append(json.RawMessage(nil), m.docs[docKey(kind, id)]...), nil
}

func (m *memoryStore) Require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	value, _ := m.Get(ctx, kind, id)
	if len(value) == 0 {
		return nil, domain.NewError(domain.NotFound)
	}
	return value, nil
}

func (m *memoryStore) List(_ context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.lists++
	values := []json.RawMessage{}
	for key, raw := range m.docs {
		if !strings.HasPrefix(key, string(kind)+"\x00") {
			continue
		}
		object, _ := jsjson.ParseBytes(raw)
		if project, _ := object.(*jsjson.Object).String("projectId"); projectID == nil || project == *projectID {
			values = append(values, raw)
		}
	}
	return values, nil
}

func (m *memoryStore) Put(_ context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.puts = append(m.puts, written{kind, string(value)})
	parsed, _ := jsjson.ParseBytes(value)
	object := parsed.(*jsjson.Object)
	id, _ := object.String("id")
	if current, ok := m.docs[docKey(kind, id)]; ok {
		stored, _ := jsjson.ParseBytes(current)
		if revision, _ := stored.(*jsjson.Object).Number("revision"); int64(revision) != expected {
			return nil, domain.NewError(domain.Conflict)
		}
	}
	raw := jsjson.MustStringify(object.Clone().Set("revision", expected+1))
	m.docs[docKey(kind, id)] = raw
	return raw, nil
}

func (m *memoryStore) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	return operation(ctx)
}

func (m *memoryStore) Audit(_ context.Context, projectID, actorID, action, targetID string, at int64) error {
	m.audits = append(m.audits, strings.Join([]string{projectID, actorID, action, targetID}, " "))
	return nil
}

func (m *memoryStore) Secret(context.Context, string, string) (store.Credential, error) {
	return store.Credential{Token: "token-1"}, nil
}

func (m *memoryStore) SecretOwner(context.Context, string) (string, error) { return m.owner, nil }

func (m *memoryStore) Redactor(context.Context, string) (func(string) string, error) {
	return m.redact, nil
}

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func newContext(t *testing.T, dependencies Dependencies) *Context {
	t.Helper()
	c, err := NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	return c
}

func contextFixture(t *testing.T) *jsjson.Object {
	t.Helper()
	return readFixture(t, "testdata/typescript-context.json")
}

func readFixture(t *testing.T, path string) *jsjson.Object {
	t.Helper()
	raw, err := os.ReadFile(path)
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

func decodeInto[T any](t *testing.T, kind string, value any) *T {
	t.Helper()
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatalf("%s: %v", kind, err)
	}
	return &out
}

func unmarshal[T any](t *testing.T, value any) *T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

func asObject(value any) *jsjson.Object {
	object, _ := value.(*jsjson.Object)
	return object
}

// testdata/typescript-context.json: the TypeScript context's basis of the same records, with the decision
// basis the requests feature answered recorded per case.
func TestBasisIsTheTypeScriptDigest(t *testing.T) {
	for _, item := range at(contextFixture(t), "basis").([]any) {
		c := item.(*jsjson.Object)
		name, _ := c.String("name")
		t.Run(name, func(t *testing.T) {
			s := newMemoryStore()
			s.add("baselines", at(c, "baseline"))
			s.add("ontologies", at(c, "ontology"))
			var calls []any
			ctx := newContext(t, Dependencies{Store: s, DecisionBasis: func(request, ontology *jsjson.Object) any {
				calls = append(calls, jsjson.Obj("request", request, "ontology", orNull(ontology)))
				return at(c, "relevant")
			}})
			project := decodeInto[cstore.Project](t, "projects", at(c, "project"))
			digest, err := ctx.Basis(t.Context(), project, asObject(at(c, "request")))
			if err != nil {
				t.Fatal(err)
			}
			if want, _ := c.String("digest"); digest != want {
				t.Errorf("basis = %s, want %s", digest, want)
			}
			if calls == nil {
				calls = []any{}
			}
			if got, want := jsjson.MustStringify(calls), jsjson.MustStringify(at(c, "calls")); string(got) != string(want) {
				t.Errorf("decision basis calls = %s\nwant %s", got, want)
			}
		})
	}
}

func TestBasisOfARequestNeedsTheDecisionBasisRule(t *testing.T) {
	ctx := newContext(t, Dependencies{Store: newMemoryStore()})
	project := &cstore.Project{ID: "p-1"}
	if _, err := ctx.Basis(t.Context(), project, nil); err != nil {
		t.Fatalf("a project's basis: %v", err)
	}
	if _, err := ctx.Basis(t.Context(), project, jsjson.Obj("id", "r-1")); codeOf(err) != domain.NotReady {
		t.Fatalf("a request's basis without the rule: %v", err)
	}
}

func TestRunBasisIsItsRequestsBasis(t *testing.T) {
	s := newMemoryStore()
	request := jsjson.Obj("id", "r-1", "projectId", "p-1", "revision", 0, "title", "T", "body", "B")
	s.add("requests", request)
	ctx := newContext(t, Dependencies{Store: s, DecisionBasis: func(*jsjson.Object, *jsjson.Object) any { return nil }})
	project := &cstore.Project{ID: "p-1"}
	id := "r-1"
	got, err := ctx.RunBasis(t.Context(), project, &cstore.RunsClass{RequestID: &id})
	if err != nil {
		t.Fatal(err)
	}
	want, _ := ctx.Basis(t.Context(), project, request)
	if got != want {
		t.Fatalf("run basis %s, request basis %s", got, want)
	}
	alone, _ := ctx.RunBasis(t.Context(), project, &cstore.RunsClass{})
	if projectOnly, _ := ctx.Basis(t.Context(), project, nil); alone != projectOnly {
		t.Fatalf("a run without a request: %s, %s", alone, projectOnly)
	}
	missing := "r-missing"
	if _, err := ctx.RunBasis(t.Context(), project, &cstore.RunsClass{RequestID: &missing}); codeOf(err) != domain.NotFound {
		t.Fatalf("a missing request: %v", err)
	}
}

func optionalNumber(object *jsjson.Object, key string, nonFinite float64) *float64 {
	value, ok := object.Get(key)
	if !ok {
		return nil
	}
	n, isNumber := value.(float64)
	if !isNumber {
		// JSON has no Infinity or NaN: a null in the fixture is the non-finite number the case logged.
		n = nonFinite
	}
	return &n
}

// tests/symphony-execution.test.ts and tests/ticket-provider-answers.test.ts judge entries through the run and
// ticket features; here the entry rule itself against the TypeScript entries of the same keys.
func TestOperationsLogKeepsOnlyPlainKeysAndFiniteNumbers(t *testing.T) {
	fixture := contextFixture(t)
	now, _ := fixture.Number("now")
	var logged []OperationsLogEntry
	ctx := newContext(t, Dependencies{Store: newMemoryStore(), Now: func() int64 { return int64(now) },
		OperationsLog: func(entry OperationsLogEntry) { logged = append(logged, entry) }})
	if !ctx.Logging() {
		t.Fatal("a context with a sink does not log")
	}
	for _, item := range at(fixture, "logCases").([]any) {
		c := item.(*jsjson.Object)
		keys := at(c, "keys").(*jsjson.Object)
		text := func(key string) string { value, _ := keys.String(key); return value }
		event, _ := c.String("event")
		ctx.Log(event, LogKeys{
			ProjectID: text("projectId"), RequestID: text("requestId"), Ticket: text("ticket"), RunID: text("runId"),
			SessionID: text("sessionId"), ConnectionID: text("connectionId"), Code: text("code"),
			Failures: optionalNumber(keys, "failures", math.Inf(1)), DueAt: optionalNumber(keys, "dueAt", math.NaN()),
		})
	}
	entries := make([]any, len(logged))
	for i, entry := range logged {
		entries[i] = entry.Object()
	}
	if got, want := jsjson.MustStringify(entries), jsjson.MustStringify(at(fixture, "logs")); string(got) != string(want) {
		t.Fatalf("entries = %s\nwant %s", got, want)
	}
	if line := string(logged[0].Line()); !strings.HasPrefix(line, `{"log":"milo_operations","event":"run.dispatched","at":`) ||
		!strings.HasSuffix(line, "}\n") {
		t.Fatalf("line = %q", line)
	}
}

// A run's cost entry keeps only plain values: a model name or profile, finite counts and prices, and owning ADR
// paths that are plain repository paths, bounded; every cost member is present, null where unset.
func TestACostEntryKeepsOnlyPlainValues(t *testing.T) {
	t.Parallel()
	var logged []OperationsLogEntry
	ctx := newContext(t, Dependencies{Store: newMemoryStore(), Now: func() int64 { return 7 },
		OperationsLog: func(entry OperationsLogEntry) { logged = append(logged, entry) }})
	price, usd := 2.5, 0.75
	paths := []string{"docs/adr/a/0001-a.md", "../etc/passwd", "docs/adr/공백 경로.md", "docs/adr//x.md"}
	for i := range 12 {
		paths = append(paths, "docs/adr/bound/"+string(rune('a'+i))+".md")
	}
	ctx.Log("run.cost", LogKeys{ProjectID: "project-1", RunID: "run-1", Ticket: "ABC-1", Cost: &CostLog{
		Kind: "change", Model: "arn:aws:bedrock:ap-northeast-1:000000000000:inference-profile/global.openai.gpt",
		InputTokens: 10, CachedInputTokens: math.NaN(), OutputTokens: 3, ActiveMS: math.Inf(1),
		Prices: runcost.Prices{InputPerMillion: &price}, USD: &usd, Canary: true, ADRPaths: paths}})
	ctx.Log("run.cost", LogKeys{RunID: "run-2", Cost: &CostLog{Kind: "a kind with words", Model: "model with spaces"}})
	if len(logged) != 2 {
		t.Fatalf("%d entries", len(logged))
	}
	first := string(logged[0].Line())
	want := `{"log":"milo_operations","event":"run.cost","at":7,"projectId":"project-1","runId":"run-1","ticket":"ABC-1",` +
		`"kind":"change","model":"arn:aws:bedrock:ap-northeast-1:000000000000:inference-profile/global.openai.gpt",` +
		`"inputTokens":10,"cachedInputTokens":0,"outputTokens":3,"activeMs":0,"inputPricePerMillion":2.5,` +
		`"cachedInputPricePerMillion":null,"outputPricePerMillion":null,"runtimePricePerHour":null,"estimatedUsd":0.75,` +
		`"canary":true,"adrPaths":["docs/adr/a/0001-a.md","docs/adr/bound/a.md","docs/adr/bound/b.md","docs/adr/bound/c.md",` +
		`"docs/adr/bound/d.md","docs/adr/bound/e.md","docs/adr/bound/f.md","docs/adr/bound/g.md","docs/adr/bound/h.md",` +
		`"docs/adr/bound/i.md"],"traceId":"` + metrics.RunTraceID("run-1") + `"}` + "\n"
	if first != want {
		t.Fatalf("line\n%s\nwant\n%s", first, want)
	}
	if second := string(logged[1].Line()); !strings.Contains(second, `"model":null`) || strings.Contains(second, "words") ||
		!strings.Contains(second, `"estimatedUsd":null,"canary":false,"adrPaths":[]`) {
		t.Fatalf("line %s", second)
	}
}

// A run's log line names the run's trace, the one its execution spans and agent traces carry, so its logs and
// traces find each other; a line of no run names none, and the entry itself is as the TypeScript server wrote it.
func TestARunsLogLineNamesTheRunsTrace(t *testing.T) {
	run := OperationsLogEntry{Event: "run.started", At: 1, RunID: "run-1"}
	want := `{"log":"milo_operations","event":"run.started","at":1,"runId":"run-1","traceId":"` + metrics.RunTraceID("run-1") + `"}` + "\n"
	if got := string(run.Line()); got != want {
		t.Fatalf("line = %q, want %q", got, want)
	}
	if trace := metrics.RunTraceID("run-1"); !regexp.MustCompile(`^[0-9a-f]{32}$`).MatchString(trace) || trace == metrics.RunTraceID("run-2") {
		t.Fatalf("trace %q", trace)
	}
	if strings.Contains(string(jsjson.MustStringify(run.Object())), "traceId") {
		t.Fatal("the entry carries the trace")
	}
	if line := string((OperationsLogEntry{Event: "events.polled", At: 1, ProjectID: "project-1"}).Line()); strings.Contains(line, "traceId") {
		t.Fatalf("line of no run = %q", line)
	}
}

// An unrecorded failure is logged by its part's name with its public category only: a panic as control_panic,
// a domain failure as its code, any other as internal_error; its text never; no failure, nothing.
func TestUnrecordedFailuresLogTheirCategoryOnly(t *testing.T) {
	var logged []OperationsLogEntry
	c := newContext(t, Dependencies{Store: newMemoryStore(),
		OperationsLog: func(entry OperationsLogEntry) { logged = append(logged, entry) }})
	secret := "token=s3cr3t from provider"
	c.LogUnrecorded("sweep", fmt.Errorf("%w: %s", ErrPanicked, secret), LogKeys{})
	c.LogUnrecorded("canary", fmt.Errorf("wrapped: %w", domain.NewError(domain.ProviderUnavailable)), LogKeys{ProjectID: "project-1"})
	c.LogUnrecorded("benchmarks", errors.New(secret), LogKeys{Code: "ignored"})
	c.LogUnrecorded("benchmarks", nil, LogKeys{})
	want := []OperationsLogEntry{
		{Event: "control.sweep_failed", Code: "control_panic"},
		{Event: "control.canary_failed", Code: "provider_unavailable", ProjectID: "project-1"},
		{Event: "control.benchmarks_failed", Code: "internal_error"},
	}
	if len(logged) != len(want) {
		t.Fatalf("logged %+v", logged)
	}
	for i, entry := range logged {
		entry.At = 0
		if entry != want[i] {
			t.Errorf("entry %d = %+v, want %+v", i, entry, want[i])
		}
		if strings.Contains(string(entry.Line()), "s3cr3t") {
			t.Errorf("entry %d carries the failure's text: %s", i, entry.Line())
		}
	}
}

func TestLoggingNeverFailsTheWork(t *testing.T) {
	quiet := newContext(t, Dependencies{Store: newMemoryStore()})
	if quiet.Logging() {
		t.Fatal("a context without a sink logs")
	}
	quiet.Log("run.ended", LogKeys{RunID: "run-1"})
	failing := newContext(t, Dependencies{Store: newMemoryStore(), OperationsLog: func(OperationsLogEntry) { panic("sink down") }})
	failing.Log("run.ended", LogKeys{RunID: "run-1"})
}

// probeSource answers probes as the fixture's provider did and records what it was asked.
type probeSource struct {
	sourceport.Port
	result  *sourceport.ProbeResult
	failure domain.Code
	probes  []sourceport.Target
	creds   []sourceport.Credential
}

func (p *probeSource) Probe(_ context.Context, connection sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	p.probes = append(p.probes, connection)
	p.creds = append(p.creds, credential)
	if p.failure != "" {
		return nil, domain.NewError(p.failure)
	}
	return p.result, nil
}

func addRecords(s *memoryStore, records *jsjson.Object) {
	for _, kind := range records.Keys() {
		values, _ := records.Get(kind)
		for _, value := range values.([]any) {
			s.add(store.Kind(kind), value)
		}
	}
}

// testdata/typescript-context.json: what the TypeScript context wrote, byte for byte, for the same probes
// (tests/context-analysis.test.ts and tests/provider-wire.test.ts judge the same records through runs).
func TestCurrentSourceRecordsWhatTheProbeSaw(t *testing.T) {
	fixture := contextFixture(t)
	now, _ := fixture.Number("now")
	for _, item := range at(fixture, "currentSource").([]any) {
		c := item.(*jsjson.Object)
		name, _ := c.String("name")
		t.Run(name, func(t *testing.T) {
			s := newMemoryStore()
			addRecords(s, at(fixture, "records").(*jsjson.Object))
			s.add("projects", at(c, "project"))
			probe := &probeSource{}
			if failure, ok := c.String("failure"); ok {
				probe.failure = domain.Code(failure)
			} else {
				answer := at(c, "probe").(*jsjson.Object)
				repository, _ := answer.String("repositoryId")
				branch, _ := answer.String("branchSha")
				probe.result = &sourceport.ProbeResult{RepositoryID: repository, BranchSHA: branch,
					Capabilities: *unmarshal[cstore.Capabilities](t, at(answer, "capabilities"))}
			}
			ctx := newContext(t, Dependencies{Store: s, Source: probe, Now: func() int64 { return int64(now) }})
			result, err := ctx.CurrentSource(t.Context(), "user-1", "p-1")
			want, _ := c.String("code")
			if want == "" && (err != nil || result != probe.result) {
				t.Fatalf("current source: %v", err)
			}
			if codeOf(err) != domain.Code(want) {
				t.Fatalf("code %q, want %q", codeOf(err), want)
			}
			project := decodeInto[cstore.Project](t, "projects", at(c, "project"))
			if len(probe.probes) != 1 || !reflect.DeepEqual(probe.probes[0].SourceConnection, project.Connection) ||
				!reflect.DeepEqual(probe.probes[0].RequiredCI, []string{"test", "lint"}) || probe.creds[0].Token != "token-1" {
				t.Fatalf("probes = %+v", probe.probes)
			}
			var puts []any
			for _, put := range s.puts {
				puts = append(puts, jsjson.Obj("kind", string(put.kind), "value", put.value))
			}
			if puts == nil {
				puts = []any{}
			}
			if got, want := jsjson.MustStringify(puts), jsjson.MustStringify(at(c, "puts")); string(got) != string(want) {
				t.Fatalf("writes = %s\nwant %s", got, want)
			}
		})
	}
}

func TestCurrentSourceRefusesADisconnectedProjectBeforeProbing(t *testing.T) {
	fixture := contextFixture(t)
	s := newMemoryStore()
	addRecords(s, at(fixture, "records").(*jsjson.Object))
	project := at(at(fixture, "currentSource").([]any)[0], "project").(*jsjson.Object).Clone().Set("status", "disconnected")
	s.add("projects", project)
	probe := &probeSource{failure: domain.ProviderDenied}
	ctx := newContext(t, Dependencies{Store: s, Source: probe})
	if _, err := ctx.CurrentSource(t.Context(), "user-1", "p-1"); codeOf(err) != domain.NotReady || len(probe.probes) != 0 || len(s.puts) != 0 {
		t.Fatalf("a disconnected project: %v, %d probes, %d writes", err, len(probe.probes), len(s.puts))
	}
}

func TestSafeSnapshotIsTheTypeScriptCheck(t *testing.T) {
	for _, item := range at(contextFixture(t), "snapshots").([]any) {
		c := item.(*jsjson.Object)
		name, _ := c.String("name")
		t.Run(name, func(t *testing.T) {
			ctx := newContext(t, Dependencies{Store: newMemoryStore()})
			result, err := ctx.SafeSnapshot(t.Context(), "p-1", unmarshal[rt.RuntimeSnapshot](t, at(c, "snapshot")))
			want, _ := c.String("code")
			if codeOf(err) != domain.Code(want) {
				t.Fatalf("code %q, want %q", codeOf(err), want)
			}
			if want == "" && !reflect.DeepEqual(result, unmarshal[rt.RuntimeSnapshot](t, at(c, "result"))) {
				t.Fatalf("snapshot = %+v", result)
			}
		})
	}
}

func TestSafeRemoteIsTheTypeScriptCheck(t *testing.T) {
	for _, item := range at(contextFixture(t), "remotes").([]any) {
		c := item.(*jsjson.Object)
		name, _ := c.String("name")
		t.Run(name, func(t *testing.T) {
			ctx := newContext(t, Dependencies{Store: newMemoryStore()})
			result, err := ctx.SafeRemote(t.Context(), "p-1", unmarshal[cstore.RemotePull](t, at(c, "remote")))
			want, _ := c.String("code")
			switch want {
			case "":
				if err != nil || !reflect.DeepEqual(result, unmarshal[cstore.RemotePull](t, at(c, "result"))) {
					t.Fatalf("pull = %+v, %v", result, err)
				}
			case "ERR_INVALID_URL":
				// Not a public failure: the caller answers it as an internal error.
				if err == nil || codeOf(err) != "" {
					t.Fatalf("an unreadable URL: %v", err)
				}
			default:
				if codeOf(err) != domain.Code(want) {
					t.Fatalf("code %q, want %q", codeOf(err), want)
				}
			}
		})
	}
}

// authority is a project with people of each kind.
func authority(t *testing.T) (*Context, *memoryStore) {
	t.Helper()
	s := newMemoryStore()
	user := func(id string, enabled, agent bool) {
		u := jsjson.Obj("id", id, "projectId", "installation", "revision", 0, "createdAt", 1, "updatedAt", 1,
			"name", id, "operator", false, "enabled", enabled)
		if agent {
			u.Set("agent", true)
		}
		s.add("users", u)
	}
	member := func(userID, role string, expert bool) {
		m := jsjson.Obj("id", MembershipID("p-1", userID), "projectId", "p-1", "revision", 0, "createdAt", 1,
			"updatedAt", 1, "userId", userID, "role", role)
		if expert {
			m.Set("domainExpert", true)
		}
		s.add("memberships", m)
	}
	user("agent", true, true)
	user("admin", true, false)
	user("expert", true, false)
	user("contributor", true, false)
	user("viewer", true, false)
	user("disabled", false, false)
	user("outsider", true, false)
	member("agent", "admin", false)
	member("admin", "admin", false)
	member("expert", "contributor", true)
	member("contributor", "contributor", false)
	member("viewer", "viewer", false)
	member("disabled", "admin", false)
	fixture := contextFixture(t)
	s.add("projects", at(at(fixture, "currentSource").([]any)[0], "project"))
	return newContext(t, Dependencies{Store: s}), s
}

func TestProjectNeedsTheCurrentRole(t *testing.T) {
	ctx, _ := authority(t)
	for _, c := range []struct {
		actor   string
		minimum cstore.RoleEnum
		want    domain.Code
	}{
		{"viewer", cstore.Viewer, ""}, {"viewer", cstore.Contributor, domain.Forbidden},
		{"contributor", cstore.Contributor, ""}, {"contributor", cstore.Admin, domain.Forbidden},
		{"admin", cstore.Admin, ""}, {"outsider", cstore.Viewer, domain.Forbidden},
		{"disabled", cstore.Viewer, domain.Unauthenticated}, {"nobody", cstore.Viewer, domain.Unauthenticated},
	} {
		project, err := ctx.Project(t.Context(), c.actor, "p-1", c.minimum)
		if codeOf(err) != c.want || (c.want == "" && project.ID != "p-1") {
			t.Errorf("%s as %s: %v", c.actor, c.minimum, err)
		}
	}
	guarded := newContext(t, Dependencies{Store: ctx.Store, ControlGuard: func(context.Context) error {
		return domain.NewError(domain.NotReady)
	}})
	if _, err := guarded.Project(t.Context(), "admin", "p-1", cstore.Viewer); codeOf(err) != domain.NotReady {
		t.Fatalf("a worker without lease authority: %v", err)
	}
}

func TestBusinessModelMeaningIsOwnedByAdministratorsAndDomainExperts(t *testing.T) {
	ctx, _ := authority(t)
	for actor, want := range map[string]domain.Code{"admin": "", "expert": "", "contributor": domain.Forbidden, "viewer": domain.Forbidden} {
		if _, err := ctx.BusinessModelOwner(t.Context(), actor, "p-1"); codeOf(err) != want {
			t.Errorf("%s: %v", actor, err)
		}
	}
}

// tests/installation-agent.test.ts: while the agent is the only administrator Milo's own work has nobody to
// act for; once a person administers the project, the work is that person's.
func TestMilosOwnWorkActsForAPersonNeverTheAgent(t *testing.T) {
	ctx, s := authority(t)
	delete(s.docs, docKey("memberships", MembershipID("p-1", "admin")))
	if admin, err := ctx.Administrator(t.Context(), "p-1"); err != nil || admin != nil {
		t.Fatalf("only the agent and a disabled person administer: %+v, %v", admin, err)
	}
	if _, err := ctx.OnBehalfOf(t.Context(), "agent", "p-1"); codeOf(err) != domain.Forbidden {
		t.Fatalf("on the agent's behalf without a person: %v", err)
	}
	ctx, _ = authority(t)
	admin, err := ctx.Administrator(t.Context(), "p-1")
	if err != nil || admin == nil || admin.ID != "admin" {
		t.Fatalf("administrator = %+v, %v", admin, err)
	}
	if user, err := ctx.OnBehalfOf(t.Context(), "agent", "p-1"); err != nil || user.ID != "admin" {
		t.Fatalf("on the agent's behalf: %+v, %v", user, err)
	}
	if user, err := ctx.OnBehalfOf(t.Context(), "contributor", "p-1"); err != nil || user.ID != "contributor" {
		t.Fatalf("on a person's behalf: %+v, %v", user, err)
	}
	if _, err := ctx.OnBehalfOf(t.Context(), "disabled", "p-1"); codeOf(err) != domain.Unauthenticated {
		t.Fatalf("on a disabled person's behalf: %v", err)
	}
}

func TestRequestWorkBelongsToItsAdministratorRequesterOrAssignee(t *testing.T) {
	ctx, _ := authority(t)
	assignee := "expert"
	request := &cstore.WorkRequest{ProjectID: "p-1", InitiatorID: "contributor", AssigneeID: &assignee}
	for actor, want := range map[string]domain.Code{"admin": "", "contributor": "", "expert": "", "viewer": domain.Forbidden} {
		if _, err := ctx.OwnRequest(t.Context(), actor, request); codeOf(err) != want {
			t.Errorf("%s: %v", actor, err)
		}
	}
	other := &cstore.WorkRequest{ProjectID: "p-1", InitiatorID: "admin"}
	if _, err := ctx.OwnRequest(t.Context(), "contributor", other); codeOf(err) != domain.Forbidden {
		t.Fatalf("another contributor's request: %v", err)
	}
}

func TestWriteAuditsOnlyWhatItDid(t *testing.T) {
	ctx, s := authority(t)
	if err := ctx.Write(t.Context(), "admin", "p-1", "project.rename", "p-1", func(context.Context) error { return nil }); err != nil {
		t.Fatal(err)
	}
	failed := ctx.Write(t.Context(), "admin", "p-1", "project.rename", "p-1", func(context.Context) error {
		return domain.NewError(domain.Conflict)
	})
	ran := false
	disabled := ctx.Write(t.Context(), "disabled", "p-1", "project.rename", "p-1", func(context.Context) error { ran = true; return nil })
	if codeOf(failed) != domain.Conflict || codeOf(disabled) != domain.Unauthenticated || ran {
		t.Fatalf("failed %v, disabled %v, ran %v", failed, disabled, ran)
	}
	if !reflect.DeepEqual(s.audits, []string{"p-1 admin project.rename p-1"}) {
		t.Fatalf("audit = %v", s.audits)
	}
}

func TestActiveNeedsAnActiveProjectOfAnActiveProvider(t *testing.T) {
	ctx := newContext(t, Dependencies{Store: newMemoryStore()})
	for _, c := range []struct {
		status   cstore.ProjectStatus
		provider cstore.Provider
		want     domain.Code
	}{
		{cstore.ProjectStatusActive, cstore.ProviderGithub, ""}, {cstore.ProjectStatusActive, cstore.Codecommit, ""},
		{cstore.ProjectStatusActive, cstore.Gitlab, domain.NotReady}, {cstore.ProjectStatusPaused, cstore.ProviderGithub, domain.NotReady},
		{cstore.NeedsAttention, cstore.ProviderGithub, domain.NotReady},
	} {
		project := &cstore.Project{Status: c.status, Connection: cstore.SourceConnection{Provider: c.provider}}
		if err := ctx.Active(project); codeOf(err) != c.want {
			t.Errorf("%s on %s: %v", c.status, c.provider, err)
		}
	}
}

// tests/execution-limits.test.ts: an installation runs 10 concurrent runs by default, and accepts only a
// finite operator concurrency from 1 to the service maximum.
func TestConcurrency(t *testing.T) {
	if ctx := newContext(t, Dependencies{Store: newMemoryStore()}); ctx.Concurrency != 10 || DefaultConcurrency != 10 {
		t.Fatalf("default concurrency %d", ctx.Concurrency)
	}
	if _, err := NewContext(Dependencies{Store: newMemoryStore(), Concurrency: MaxConcurrency + 1}); !errors.Is(err, ErrConcurrency) {
		t.Fatalf("above the maximum: %v", err)
	}
	for value, want := range map[string]int{"": DefaultConcurrency, "4": 4, "50": MaxConcurrency, " 7 ": 7, "0x10": 16, "1e1": 10, "3.0": 3} {
		if got, err := ConcurrencySetting(value); err != nil || got != want {
			t.Errorf("%q = %d, %v", value, got, err)
		}
	}
	for _, invalid := range []string{"0", "-1", "2.5", "ten", "51", "Infinity", " ", "0x1p4", "1_0"} {
		if _, err := ConcurrencySetting(invalid); !errors.Is(err, ErrConcurrency) {
			t.Errorf("%q accepted", invalid)
		}
	}
}

// An installation's daily token cap is 400,000,000 by default, and the operator's must be a whole number from 1
// to the service maximum.
func TestDailyTokenLimit(t *testing.T) {
	if ctx := newContext(t, Dependencies{Store: newMemoryStore()}); ctx.DailyTokenLimit != 400_000_000 {
		t.Fatalf("default daily token limit %v", ctx.DailyTokenLimit)
	}
	for _, refused := range []float64{MaxDailyTokenLimit + 1, 0.5, -3} {
		if _, err := NewContext(Dependencies{Store: newMemoryStore(), DailyTokenLimit: refused}); !errors.Is(err, ErrDailyTokenLimit) {
			t.Errorf("%v: %v", refused, err)
		}
	}
	for value, want := range map[string]float64{"": DefaultDailyTokenLimit, "1": 1, "100000000": 100_000_000, "1000000000000": MaxDailyTokenLimit} {
		if got, err := DailyTokenLimitSetting(value); err != nil || got != want {
			t.Errorf("%q = %v, %v", value, got, err)
		}
	}
	for _, invalid := range []string{"0", "-1", "2.5", "ten", "1000000000001", "Infinity", " "} {
		if _, err := DailyTokenLimitSetting(invalid); !errors.Is(err, ErrDailyTokenLimit) {
			t.Errorf("%q accepted", invalid)
		}
	}
}

func TestEntityStartsARecord(t *testing.T) {
	ctx := newContext(t, Dependencies{Store: newMemoryStore(), Now: func() int64 { return 42 }})
	entity, err := ctx.Entity("p-1", "")
	if err != nil || len(entity.ID) != 36 {
		t.Fatalf("entity = %+v, %v", entity, err)
	}
	fixed, _ := ctx.Entity("p-1", "e-1")
	if got := string(jsjson.MustStringify(fixed.Object())); got != `{"id":"e-1","projectId":"p-1","revision":0,"createdAt":42,"updatedAt":42}` {
		t.Fatalf("entity = %s", got)
	}
	if _, ok := ctx.Telemetry.(telemetry.Disabled); !ok || ctx.Telemetry.Enabled() {
		t.Fatal("a context without telemetry exports")
	}
}

func TestReadingListsTheWorkListOncePerTick(t *testing.T) {
	s := newMemoryStore()
	ctx := newContext(t, Dependencies{Store: s})
	err := ctx.Reading(t.Context(), func(ctx2 context.Context) error {
		_, _ = ctx.Store.List(ctx2, "runs", nil)
		_, _ = ctx.Store.List(ctx2, "runs", nil)
		return nil
	})
	if err != nil || s.lists != 1 {
		t.Fatalf("lists in a tick = %d, %v", s.lists, err)
	}
	_, _ = ctx.Store.List(t.Context(), "runs", nil)
	if s.lists != 2 {
		t.Fatalf("lists outside a tick = %d", s.lists)
	}
}

// pullSource answers pull requests and snapshots and records the connections it was asked about.
type pullSource struct {
	sourceport.Port
	pull     *cstore.RemotePull
	snapshot *rt.RuntimeSnapshot
	targets  []sourceport.Target
}

func (p *pullSource) Pull(_ context.Context, target sourceport.Target, _ sourceport.Credential, _ string) (*cstore.RemotePull, error) {
	p.targets = append(p.targets, target)
	return p.pull, nil
}

func (p *pullSource) FindPull(_ context.Context, target sourceport.Target, _ sourceport.Credential, _ string) (*cstore.RemotePull, error) {
	p.targets = append(p.targets, target)
	return p.pull, nil
}

func (p *pullSource) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	return p.snapshot, nil
}

// Providers read only the project's current required external CI, never a caller-chosen list, and what they
// answer is checked against the owning project's credentials.
func TestTheSourcePortJudgesTheProjectsCIAndCredentials(t *testing.T) {
	fixture := contextFixture(t)
	s := newMemoryStore()
	addRecords(s, at(fixture, "records").(*jsjson.Object))
	s.add("projects", at(at(fixture, "currentSource").([]any)[0], "project"))
	remote := unmarshal[cstore.RemotePull](t, at(at(fixture, "remotes").([]any)[1], "remote"))
	snapshot := unmarshal[rt.RuntimeSnapshot](t, at(at(fixture, "snapshots").([]any)[2], "snapshot"))
	port := &pullSource{pull: remote, snapshot: snapshot}
	ctx := newContext(t, Dependencies{Store: s, Source: port})
	target := sourceport.Target{SourceConnection: cstore.SourceConnection{CredentialID: "cred-1"}, RequiredCI: []string{"chosen"}}
	pull, err := ctx.Source.Pull(t.Context(), target, sourceport.Credential{}, "7")
	if err != nil || pull.Complete || pull.Title != "uses [REDACTED]" {
		t.Fatalf("pull = %+v, %v", pull, err)
	}
	if _, err := ctx.Source.FindPull(t.Context(), target, sourceport.Credential{}, "milo/fix"); err != nil {
		t.Fatal(err)
	}
	for _, asked := range port.targets {
		if !reflect.DeepEqual(asked.RequiredCI, []string{"test", "lint"}) {
			t.Fatalf("required CI = %v", asked.RequiredCI)
		}
	}
	port.pull = nil
	if found, err := ctx.Source.FindPull(t.Context(), target, sourceport.Credential{}, "milo/none"); err != nil || found != nil {
		t.Fatalf("no pull request: %+v, %v", found, err)
	}
	if _, err := ctx.Source.Snapshot(t.Context(), target.SourceConnection, sourceport.Credential{}, "abc"); codeOf(err) != domain.ProviderUnavailable {
		t.Fatalf("a snapshot naming a credential: %v", err)
	}
	s.owner = "p-other"
	port.pull = remote
	if _, err := ctx.Source.Pull(t.Context(), target, sourceport.Credential{}, "7"); err != nil {
		t.Fatal(err)
	}
	if last := port.targets[len(port.targets)-1]; len(last.RequiredCI) != 0 || last.RequiredCI == nil {
		t.Fatalf("a credential of no project reads no CI: %v", last.RequiredCI)
	}
}

// recordingRunner records the inputs a runner was sent.
type recordingRunner struct {
	runtimeplatform.Runner
	inputs []any
}

func (r *recordingRunner) Perform(_ context.Context, input any, _ *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	r.inputs = append(r.inputs, input)
	return &runtimeplatform.WorkResult{}, nil
}

func (r *recordingRunner) Assess(_ context.Context, input *jsjson.Object, _ *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	r.inputs = append(r.inputs, input)
	return &rt.RuntimeReviewResult{}, nil
}

func (r *recordingRunner) Check(_ context.Context, input *jsjson.Object, _ *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	r.inputs = append(r.inputs, input)
	return &rt.RuntimeCheckResult{}, nil
}

// Every input the control service sends a runner keeps only what the runtime contract defines.
func TestTheRunnerIsSentOnlyTheContractsInputs(t *testing.T) {
	runner := &recordingRunner{}
	ctx := newContext(t, Dependencies{Store: newMemoryStore(), Runner: runner})
	work := jsjson.Obj("decisions", []any{}, "remainingMs", 1000, "internal", "not sent")
	review := jsjson.Obj("pull", jsjson.Obj("remoteId", "7"), "remainingMs", 5, "scope", "kept last", "internal", "x")
	_, _ = ctx.Runner.Perform(t.Context(), work, nil)
	_, _ = ctx.Runner.Assess(t.Context(), review, nil)
	want := []any{runtimeplatform.ContractWork(work), runtimeplatform.ContractReview(review)}
	if got := jsjson.MustStringify(runner.inputs); string(got) != string(jsjson.MustStringify(want)) ||
		strings.Contains(string(got), "internal") {
		t.Fatalf("inputs = %s", got)
	}
	if err := ctx.Runner.(runtimeplatform.Sweeper).Sweep(t.Context(), nil, 1, nil); !errors.Is(err, errors.ErrUnsupported) {
		t.Fatalf("a runner that cannot sweep: %v", err)
	}
	if _, err := ctx.Runner.(runtimeplatform.Observer).Observe(t.Context(), "run-1", nil); !errors.Is(err, errors.ErrUnsupported) {
		t.Fatalf("a runner that cannot observe: %v", err)
	}
}

// The runner is sent a profile's UI test, a run's fixed UI tests and a check's kind only when the context's
// projection allows them: a context of the zero projection withholds them, as every installation does, and one
// of runtimeplatform.CurrentInputs sends them in their place; neither sends a key the contract does not define.
func TestTheContractRunnerSendsWhatItsProjectionAllows(t *testing.T) {
	uiTest := jsjson.Obj("seed", []any{"node", "seed.mjs"})
	tests := []any{jsjson.Obj("scenarioId", "s1", "steps", []any{jsjson.Obj("action", "goto", "route", "/")})}
	work := func() *jsjson.Object {
		return jsjson.Obj("run", jsjson.Obj("profile", jsjson.Obj("name", "p", "factory", jsjson.Obj("uiTest", uiTest))),
			"evaluationUiTests", tests, "remainingMs", 1000, "internal", "not sent")
	}
	check := func() *jsjson.Object {
		return jsjson.Obj("checks", []any{jsjson.Obj("name", "unit", "command", []any{"npm", "test"}, "kind", "lint")},
			"internal", "not sent")
	}
	for _, c := range []struct {
		name        string
		inputs      runtimeplatform.InputProjection
		work, check string
	}{
		{"release", runtimeplatform.InputProjection{},
			`{"run":{"profile":{"name":"p","factory":{}}},"remainingMs":1000}`,
			`{"checks":[{"name":"unit","command":["npm","test"]}]}`},
		{"current", runtimeplatform.CurrentInputs,
			`{"run":{"profile":{"name":"p","factory":{"uiTest":{"seed":["node","seed.mjs"]}}}},"evaluationUiTests":[{"scenarioId":"s1","steps":[{"action":"goto","route":"/"}]}],"remainingMs":1000}`,
			`{"checks":[{"name":"unit","command":["npm","test"],"kind":"lint"}]}`},
	} {
		t.Run(c.name, func(t *testing.T) {
			runner := &recordingRunner{}
			ctx := newContext(t, Dependencies{Store: newMemoryStore(), Runner: runner, RuntimeInputs: c.inputs})
			_, _ = ctx.Runner.Perform(t.Context(), work(), nil)
			_, _ = ctx.Runner.Check(t.Context(), check(), nil)
			if len(runner.inputs) != 2 {
				t.Fatalf("inputs = %v", runner.inputs)
			}
			if got := string(jsjson.MustStringify(runner.inputs[0])); got != c.work {
				t.Errorf("work = %s\nwant %s", got, c.work)
			}
			if got := string(jsjson.MustStringify(runner.inputs[1])); got != c.check {
				t.Errorf("check = %s\nwant %s", got, c.check)
			}
		})
	}
}
