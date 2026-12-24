// Package replaytest replays, against a real local PostgreSQL store, the calls the TypeScript tests made on the
// projects and factory-loop services, as their recorder wrote them (projects/handler/testdata/record-services.ts):
// each call starts from the records the TypeScript call started from, with the project secrets and the
// installation's registered values, the clock it read, and a source provider that answers as the TypeScript one
// did, and its outcome — the failure's code, the answer, every record afterwards and the audit entries it wrote —
// is compared with the TypeScript call's byte for byte, the ids of records both calls created mapped onto each
// other. It is test support only.
package replaytest

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Kinds are the kinds the recorder lists before and after each call.
var Kinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "examples", "policies", "operations", "feedback", "reviews", "evolutions",
	"evaluationCases", "benchmarks", "factoryDefinitions", "factoryLoopDefinitions"}

// Fixture is a recorder's output: records and record sets kept once each, and the calls naming them by index.
type Fixture struct {
	Records []string           `json:"records"`
	States  []map[string][]int `json:"states"`
	Cases   []Case             `json:"cases"`

	// parsed are the records, each parsed once per fixture (see record); nothing outside this file edits them.
	parsed  sync.Once
	records []record
}

// record is a recorded record as parsed once: its id, project and revision, and its JSON in jsjson's form.
type record struct {
	id, projectID string
	revision      int64
	text          string
}

var (
	// known are the records of every fixture read so far by their text, as recorded and in jsjson's form: a store
	// lists most of them back unchanged after each call, and RecordText answers those without parsing them again.
	known sync.Map // string → record
	// signatures are the signatures (see signature) of recorded records, by text, worked out so far.
	signatures sync.Map // string → string
)

// RecordText is a stored record's id and its JSON in jsjson's form. A text a fixture read so far records is
// answered from what reading it found; any other is parsed.
func RecordText(t testing.TB, raw []byte) (string, string) {
	t.Helper()
	if r, ok := known.Load(string(raw)); ok {
		return r.(record).id, r.(record).text
	}
	object := Object(t, raw)
	id, _ := object.String("id")
	return id, string(jsjson.MustStringify(object))
}

// record is the fixture's record at index. The records are parsed on the first call, once per fixture, so the
// replays that list a record set again and again read each record's JSON once; what they answer are strings,
// which no caller can change for another.
func (f *Fixture) record(t testing.TB, index int) record {
	t.Helper()
	f.parsed.Do(func() {
		records := make([]record, len(f.Records))
		for i, text := range f.Records {
			object := Object(t, []byte(text))
			id, _ := object.String("id")
			projectID, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			records[i] = record{id: id, projectID: projectID, revision: int64(revision), text: string(jsjson.MustStringify(object))}
			known.Store(text, records[i])
			known.Store(records[i].text, records[i])
		}
		f.records = records
	})
	if len(f.records) != len(f.Records) {
		t.Fatal("the fixture's records were not read")
	}
	return f.records[index]
}

// Case is one recorded call.
type Case struct {
	Test        string          `json:"test"`
	Service     string          `json:"service"`
	Call        string          `json:"call"`
	Args        json.RawMessage `json:"args"`
	Now         float64         `json:"now"`
	Origins     []string        `json:"origins"`
	Concurrency int             `json:"concurrency"`
	Source      []SourceCall    `json:"source"`
	Hooks       []struct {
		Hook string          `json:"hook"`
		Args json.RawMessage `json:"args"`
	} `json:"hooks"`
	Secrets []struct {
		ProjectID  string           `json:"projectId"`
		ID         string           `json:"id"`
		Credential store.Credential `json:"credential"`
	} `json:"secrets"`
	Sensitive []string `json:"sensitive"`
	Before    int      `json:"before"`
	After     int      `json:"after"`
	// Audits are nil when a hook wrote: the records afterwards are then those the hook started from.
	Audits *[]struct {
		ProjectID string  `json:"projectId"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"audits"`
	Result  json.RawMessage `json:"result"`
	Failure *string         `json:"failure"`
}

// SourceCall is one call the TypeScript service made on the source port and what the provider answered.
type SourceCall struct {
	Operation  string          `json:"operation"`
	Connection json.RawMessage `json:"connection"`
	Credential json.RawMessage `json:"credential"`
	Input      json.RawMessage `json:"input"`
	Answer     json.RawMessage `json:"answer"`
	Failure    *string         `json:"failure"`
	Now        float64         `json:"now"`
}

var (
	loading sync.Mutex
	loaded  = map[string]*Fixture{}
)

// Load reads a gzipped fixture once per process.
func Load(t *testing.T, path string) *Fixture {
	t.Helper()
	loading.Lock()
	defer loading.Unlock()
	if f, ok := loaded[path]; ok {
		return f
	}
	file, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		t.Fatal(err)
	}
	data, err := io.ReadAll(reader)
	if err != nil {
		t.Fatal(err)
	}
	var f Fixture
	if err := json.Unmarshal(data, &f); err != nil {
		t.Fatal(err)
	}
	loaded[path] = &f
	return &f
}

// Value is recorded JSON as a jsjson value.
func Value(t testing.TB, raw []byte) any {
	t.Helper()
	if len(raw) == 0 {
		return nil
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return value
}

// Object is recorded JSON as a jsjson object.
func Object(t testing.TB, raw []byte) *jsjson.Object {
	object, _ := Value(t, raw).(*jsjson.Object)
	return object
}

// World is what one call runs on: the store, the context made for the call and its source port.
type World struct {
	Store  *store.Store
	Ctx    *platform.Context
	Source *Source
	// Hooks are the hook calls the replayed call made, as "hook id".
	Hooks []string
	// Pool reaches the store's tables directly; Start sets it.
	Pool *pgxpool.Pool
	now  *int64
}

// Now is the call's clock.
func (w *World) Now() int64 { return *w.now }

// Replay runs every recorded call of the fixture that keep selects (nil for all) through call, one Go subtest
// per TypeScript test, in parallel, each on a store of its own, and compares each call's outcome with the
// TypeScript one. call answers the JSON value the service answered (compared with the recorded answer unless the
// call failed) or the failure.
//
// configure, when given, completes the dependencies of each call's context, such as the requests feature's
// decision basis rule.
func Replay(t *testing.T, f *Fixture, keep func(Case) bool, call func(t *testing.T, c Case, w *World) (any, error),
	configure ...func(*platform.Dependencies)) {
	var order []string
	groups := map[string][]Case{}
	for _, c := range f.Cases {
		if keep != nil && !keep(c) {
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
			pool := db.Pool(2)
			t.Cleanup(pool.Close)
			for index, c := range groups[name] {
				t.Run(fmt.Sprintf("%d %s", index, c.Call), func(t *testing.T) { replayOne(t, f, c, s, pool, call, configure) })
			}
		})
	}
}

// StateRecords are the records of a record set by kind and id, each as its JSON. The maps are the caller's own.
func StateRecords(t testing.TB, f *Fixture, index int) map[string]map[string]string {
	t.Helper()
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

// reset empties the store and writes the record set into it as it stands, each record at its revision, with the
// secrets and registered values the call started with.
func reset(t *testing.T, f *Fixture, c Case, s *store.Store, pool *pgxpool.Pool) {
	t.Helper()
	ctx := t.Context()
	if _, err := pool.Exec(ctx, "TRUNCATE documents, revisions, audit, secrets"); err != nil {
		t.Fatal(err)
	}
	batch := []string{}
	arguments := []any{}
	for kind, items := range f.States[c.Before] {
		for _, item := range items {
			r := f.record(t, item)
			n := len(arguments)
			batch = append(batch, fmt.Sprintf("($%d,$%d,$%d,$%d,$%d)", n+1, n+2, n+3, n+4, n+5))
			arguments = append(arguments, kind, r.id, r.projectID, r.revision, r.text)
		}
	}
	for len(batch) > 0 {
		size := min(len(batch), 1000)
		values := strings.Join(rebased(batch[:size]), ",")
		part := arguments[:size*5]
		if _, err := pool.Exec(ctx, "INSERT INTO documents(kind,id,project_id,revision,body) VALUES "+values, part...); err != nil {
			t.Fatal(err)
		}
		if _, err := pool.Exec(ctx, "INSERT INTO revisions(kind,id,project_id,revision,body) VALUES "+values, part...); err != nil {
			t.Fatal(err)
		}
		batch, arguments = batch[size:], arguments[size*5:]
	}
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for _, secret := range c.Secrets {
			if err := s.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	for _, value := range c.Sensitive {
		s.RegisterSensitiveValue(value)
	}
}

// rebased numbers the placeholders of value tuples from $1 again.
func rebased(tuples []string) []string {
	out := make([]string, len(tuples))
	for i := range tuples {
		n := i * 5
		out[i] = fmt.Sprintf("($%d,$%d,$%d,$%d,$%d)", n+1, n+2, n+3, n+4, n+5)
	}
	return out
}

func replayOne(t *testing.T, f *Fixture, c Case, s *store.Store, pool *pgxpool.Pool, call func(t *testing.T, c Case, w *World) (any, error),
	configure []func(*platform.Dependencies)) {
	reset(t, f, c, s, pool)
	now := int64(c.Now)
	source := &Source{t: t, calls: c.Source, now: &now}
	concurrency := c.Concurrency
	dependencies := platform.Dependencies{Store: s, Source: source, Origins: c.Origins, Concurrency: concurrency,
		Now: func() int64 { return now }}
	for _, apply := range configure {
		apply(&dependencies)
	}
	ctx, err := platform.NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	w := &World{Store: s, Ctx: ctx, Source: source, now: &now}
	result, failure := call(t, c, w)
	if c.Failure != nil {
		if failure == nil || (*c.Failure != "thrown" && Code(failure) != domain.Code(*c.Failure)) {
			t.Fatalf("failure = %v (%s), want %s", failure, Code(failure), *c.Failure)
		}
	} else if failure != nil {
		t.Fatalf("failure = %v (%s), want none", failure, Code(failure))
	}
	if len(source.mismatch) > 0 {
		t.Errorf("source calls:\n%s", strings.Join(source.mismatch, "\n"))
	}
	if source.next != len(source.calls) {
		t.Errorf("source calls: %d made, TypeScript made %d", source.next, len(source.calls))
	}
	var hooks []string
	for _, hook := range c.Hooks {
		id, _ := Object(t, hook.Args).String("id")
		hooks = append(hooks, hook.Hook+" "+id)
	}
	if !slices.Equal(w.Hooks, hooks) {
		t.Errorf("hooks %q, want %q", w.Hooks, hooks)
	}
	mapping := expectRecords(t, f, c, s)
	if _, unanswered := result.(Unanswered); c.Failure == nil && !unanswered {
		got := replaceIDs(string(jsjson.MustStringify(result)), mapping)
		if want := string(jsjson.MustStringify(Value(t, c.Result))); got != want {
			t.Errorf("answer:\n got %s\nwant %s", got, want)
		}
	}
	if c.Audits == nil {
		return
	}
	var audits, wantAudits []string
	projects := []string{"installation"}
	for id := range StateRecords(t, f, c.After)["projects"] {
		projects = append(projects, id)
	}
	for id := range storeRecords(t, s)["projects"] {
		if !slices.Contains(projects, id) {
			projects = append(projects, id)
		}
	}
	for _, id := range projects {
		entries, err := s.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			audits = append(audits, replaceIDs(strings.Join([]string{id, entry.ActorID, entry.Action, entry.TargetID,
				jsjson.FormatNumber(float64(entry.At))}, " "), mapping))
		}
	}
	for _, entry := range *c.Audits {
		wantAudits = append(wantAudits, strings.Join([]string{entry.ProjectID, entry.ActorID, entry.Action, entry.TargetID,
			jsjson.FormatNumber(entry.At)}, " "))
	}
	slices.Sort(audits)
	slices.Sort(wantAudits)
	if !slices.Equal(audits, wantAudits) {
		t.Errorf("audit entries:\n got %q\nwant %q", audits, wantAudits)
	}
}

// Unanswered is the answer of a call whose answer the call's test compares itself.
type Unanswered struct{}

// Start is a store of the test's own holding the records, secrets and registered values the recorded call c
// started from, and a context over it whose clock stands at the call's time and whose source port answers the
// calls given, in order.
func Start(t *testing.T, f *Fixture, c Case, calls []SourceCall, configure ...func(*platform.Dependencies)) *World {
	t.Helper()
	db := apitest.NewDatabase(t)
	s := db.Store()
	pool := db.Pool(2)
	t.Cleanup(pool.Close)
	reset(t, f, c, s, pool)
	now := int64(c.Now)
	source := &Source{t: t, calls: calls, now: &now}
	dependencies := platform.Dependencies{Store: s, Source: source, Origins: c.Origins, Concurrency: c.Concurrency,
		Now: func() int64 { return now }}
	for _, apply := range configure {
		apply(&dependencies)
	}
	ctx, err := platform.NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	return &World{Store: s, Ctx: ctx, Source: source, Pool: pool, now: &now}
}

// Records are every record of the store by kind and id, each as its JSON.
func (w *World) Records(t *testing.T) map[string]map[string]string { return storeRecords(t, w.Store) }

// Find is the first recorded call of the test whose name holds test and of the call, at or after index skip of
// those.
func (f *Fixture) Find(t *testing.T, test, call string, skip int) Case {
	t.Helper()
	for _, c := range f.Cases {
		if strings.Contains(c.Test, test) && c.Call == call {
			if skip == 0 {
				return c
			}
			skip--
		}
	}
	t.Fatalf("no recorded %s call in %q", call, test)
	return Case{}
}

// Code is the public code of a failure, "" for none.
func Code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func storeRecords(t *testing.T, s *store.Store) map[string]map[string]string {
	out := map[string]map[string]string{}
	for _, kind := range Kinds {
		raws, err := s.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
		}
		if len(raws) == 0 {
			continue
		}
		out[kind] = map[string]string{}
		for _, raw := range raws {
			id, text := RecordText(t, raw)
			out[kind][id] = text
		}
	}
	return out
}

// expectRecords compares every record of the store with those the TypeScript call left, the records the Go call
// created mapped to those the TypeScript call created, and answers that mapping.
func expectRecords(t *testing.T, f *Fixture, c Case, s *store.Store) map[string]string {
	t.Helper()
	before := StateRecords(t, f, c.Before)
	wanted := StateRecords(t, f, c.After)
	goAfter := storeRecords(t, s)
	mapping := freshIDs(t, before, goAfter, wanted)
	for _, kind := range Kinds {
		records := wanted[kind]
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
		for goID, goText := range goAfter[kind] {
			if _, ok := records[goID]; !ok && mapping[goID] == "" {
				t.Errorf("%s %s was written, TypeScript wrote no such record: %s", kind, goID, goText)
			}
		}
	}
	return mapping
}

// signature is a record with its id and connection credential set aside, the ids mapped so far replaced. That of
// a recorded record, with no mapping, is worked out once per text.
func signature(t *testing.T, text string, mapping map[string]string) string {
	if mapping == nil {
		if known, ok := signatures.Load(text); ok {
			return known.(string)
		}
		out := mappedSignature(t, text, nil)
		signatures.Store(text, out)
		return out
	}
	return mappedSignature(t, text, mapping)
}

func mappedSignature(t *testing.T, text string, mapping map[string]string) string {
	object := Object(t, []byte(replaceIDs(text, mapping))).Clone().Set("id", "")
	if connection, ok := object.Object("connection"); ok {
		object.Set("connection", connection.Clone().Set("credentialId", ""))
	}
	return string(jsjson.MustStringify(object))
}

// freshIDs maps the ids of the records the Go call created, and the credentials of new connections, to those the
// TypeScript call created: a new record is the TypeScript one that reads the same once both ids are set aside and
// the ids mapped so far are replaced, matched again until nothing more matches; when nothing matches, a last one
// of a kind left on each side is mapped, and matching goes on.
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
	link := func(kind, goID, tsID string) {
		mapping[goID] = tsID
		a, b := Object(t, []byte(goAfter[kind][goID])), Object(t, []byte(tsAfter[kind][tsID]))
		if x, ok := a.Object("connection"); ok {
			if y, ok := b.Object("connection"); ok {
				from, _ := x.String("credentialId")
				to, _ := y.String("credentialId")
				if from != to && from != "" {
					mapping[from] = to
				}
			}
		}
	}
	sides := func(kind string) ([]string, []string) {
		taken := map[string]bool{}
		for _, id := range mapping {
			taken[id] = true
		}
		goNew := fresh(kind, goAfter[kind], tsAfter[kind], func(id string) bool { _, ok := mapping[id]; return ok })
		tsNew := fresh(kind, tsAfter[kind], goAfter[kind], func(id string) bool { return taken[id] })
		return goNew, tsNew
	}
	// A record both calls changed keeps its id; a credential each sealed anew for it is mapped.
	for kind, records := range tsAfter {
		for id, text := range records {
			if goText, ok := goAfter[kind][id]; ok {
				x, _ := Object(t, []byte(goText)).Object("connection")
				y, _ := Object(t, []byte(text)).Object("connection")
				from, _ := x.String("credentialId")
				to, _ := y.String("credentialId")
				if from != to && from != "" && !strings.Contains(before[kind][id], from) {
					mapping[from] = to
				}
			}
		}
	}
	for {
		changed := false
		for _, kind := range Kinds {
			goNew, tsNew := sides(kind)
			bySignature := map[string][]string{}
			for _, id := range tsNew {
				key := signature(t, tsAfter[kind][id], nil)
				bySignature[key] = append(bySignature[key], id)
			}
			for _, id := range goNew {
				if found := bySignature[signature(t, goAfter[kind][id], mapping)]; len(found) == 1 {
					link(kind, id, found[0])
					changed = true
				}
			}
		}
		if changed {
			continue
		}
		for _, kind := range Kinds {
			if goNew, tsNew := sides(kind); len(goNew) == 1 && len(tsNew) == 1 {
				link(kind, goNew[0], tsNew[0])
				changed = true
				break
			}
		}
		if !changed {
			return mapping
		}
	}
}

func replaceIDs(text string, mapping map[string]string) string {
	for from, to := range mapping {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

// Source answers each source port call as the TypeScript provider answered the recorded one, in order, and
// moves the clock to when that answer came.
type Source struct {
	t        *testing.T
	calls    []SourceCall
	next     int
	now      *int64
	mismatch []string
}

var _ sourceport.Port = (*Source)(nil)

func (s *Source) take(operation string, credential sourceport.Credential, check func(call SourceCall) string) (*SourceCall, error) {
	if s.next >= len(s.calls) {
		s.mismatch = append(s.mismatch, fmt.Sprintf("an extra %s call", operation))
		return nil, errors.New("an unexpected source call")
	}
	call := &s.calls[s.next]
	s.next++
	if call.Operation != operation {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d: %s, TypeScript made %s", s.next, operation, call.Operation))
		return nil, errors.New("an unexpected source call")
	}
	token, _ := Object(s.t, call.Credential).String("token")
	if token != credential.Token {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d %s: credential %q, TypeScript sent %q", s.next, operation, credential.Token, token))
	}
	if problem := check(*call); problem != "" {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d %s: %s", s.next, operation, problem))
	}
	*s.now = int64(call.Now)
	if call.Failure != nil {
		if *call.Failure == "thrown" {
			return nil, errors.New("the provider failed")
		}
		return nil, domain.NewError(domain.Code(*call.Failure))
	}
	return call, nil
}

// Calls is how many recorded calls were answered.
func (s *Source) Calls() int { return s.next }

func (s *Source) inputs(call SourceCall) []any {
	items, _ := Value(s.t, call.Input).([]any)
	return items
}

func (s *Source) connected(call SourceCall, connection cstore.SourceConnection) string {
	recorded := Object(s.t, call.Connection)
	for key, value := range map[string]string{"origin": connection.Origin, "repository": connection.Repository,
		"branch": connection.Branch, "provider": string(connection.Provider)} {
		if want, _ := recorded.String(key); want != value {
			return fmt.Sprintf("%s %q, TypeScript sent %q", key, value, want)
		}
	}
	return ""
}

// Probe answers the recorded probe.
func (s *Source) Probe(_ context.Context, connection sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	call, err := s.take("probe", credential, func(call SourceCall) string { return s.connected(call, connection.SourceConnection) })
	if err != nil {
		return nil, err
	}
	var answer struct {
		RepositoryID   string              `json:"repositoryId"`
		Repository     string              `json:"repository"`
		BranchSHA      string              `json:"branchSha"`
		CloneURL       string              `json:"cloneUrl"`
		Capabilities   cstore.Capabilities `json:"capabilities"`
		EnforcedChecks []string            `json:"enforcedChecks"`
	}
	if err := json.Unmarshal(call.Answer, &answer); err != nil {
		s.t.Fatal(err)
	}
	return &sourceport.ProbeResult{RepositoryID: answer.RepositoryID, Repository: answer.Repository, BranchSHA: answer.BranchSHA,
		CloneURL: answer.CloneURL, Capabilities: answer.Capabilities, EnforcedChecks: answer.EnforcedChecks}, nil
}

// Snapshot answers the recorded snapshot.
func (s *Source) Snapshot(_ context.Context, connection cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	call, err := s.take("snapshot", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) == 0 || inputs[0] != sha {
			return fmt.Sprintf("sha %s, TypeScript read %v", sha, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var snapshot rt.RuntimeSnapshot
	if err := json.Unmarshal(call.Answer, &snapshot); err != nil {
		s.t.Fatal(err)
	}
	return &snapshot, nil
}

// ContainsCommit answers the recorded ancestry read.
func (s *Source) ContainsCommit(_ context.Context, _ cstore.SourceConnection, credential sourceport.Credential, version, commit string) (*bool, error) {
	call, err := s.take("containsCommit", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) != 2 || inputs[0] != version || inputs[1] != commit {
			return fmt.Sprintf("%s %s, TypeScript asked %v", version, commit, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var held *bool
	if err := json.Unmarshal(call.Answer, &held); err != nil {
		s.t.Fatal(err)
	}
	return held, nil
}

// VerifyReviewer answers the recorded reviewer check.
func (s *Source) VerifyReviewer(_ context.Context, _ cstore.SourceConnection, credential sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	call, err := s.take("verifyReviewer", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) != 1 || inputs[0] != identity {
			return fmt.Sprintf("%s, TypeScript asked %v", identity, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var answer struct {
		Identity    string   `json:"identity"`
		DisplayName string   `json:"displayName"`
		Person      *bool    `json:"person"`
		Access      *bool    `json:"access"`
		Reasons     []string `json:"reasons"`
	}
	if err := json.Unmarshal(call.Answer, &answer); err != nil {
		s.t.Fatal(err)
	}
	return &sourceport.ReviewerCheck{Identity: answer.Identity, DisplayName: answer.DisplayName, Person: answer.Person,
		Access: answer.Access, Reasons: answer.Reasons}, nil
}

func (s *Source) unexpected(operation string) error {
	s.mismatch = append(s.mismatch, "an unrecorded "+operation+" call")
	return errors.New("an unexpected source call")
}

// The operations no recorded call of these services makes.

func (s *Source) Pull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, s.unexpected("pull")
}
func (s *Source) FindPull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, s.unexpected("findPull")
}
func (s *Source) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	return nil, s.unexpected("branchPulls")
}
func (s *Source) ReadBranch(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*string, error) {
	return nil, s.unexpected("readBranch")
}
func (s *Source) Publish(context.Context, cstore.SourceConnection, sourceport.Credential, sourceport.PublishInput, sourceport.Authorize) (*cstore.RemotePull, error) {
	return nil, s.unexpected("publish")
}
func (s *Source) RerunChecks(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) ([]string, error) {
	return nil, s.unexpected("rerunChecks")
}
func (s *Source) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	return nil, s.unexpected("ciFailures")
}
func (s *Source) SetTierLabel(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *reviewtier.Tier, sourceport.Authorize) error {
	return s.unexpected("setTierLabel")
}
func (s *Source) UpsertTierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *string, string, sourceport.Authorize) (string, error) {
	return "", s.unexpected("upsertTierComment")
}
func (s *Source) ReviewState(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) (*sourceport.PullReviewState, error) {
	return nil, s.unexpected("reviewState")
}
func (s *Source) RequestReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.ReviewRequest, sourceport.Authorize) error {
	return s.unexpected("requestReview")
}
func (s *Source) WithdrawReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.unexpected("withdrawReview")
}
func (s *Source) TierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull) (*sourceport.TierComment, error) {
	return nil, s.unexpected("tierComment")
}
func (s *Source) Merge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.unexpected("merge")
}
func (s *Source) CancelMerge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.Authorize) error {
	return s.unexpected("cancelMerge")
}

// Actor is the user a call's arguments record, as recorded.
func Actor(t testing.TB, value any) *cstore.User {
	t.Helper()
	var user cstore.User
	if err := cstore.Decode("users", jsjson.MustStringify(value), &user); err != nil {
		t.Fatal(err)
	}
	return &user
}

// Raw is a stored record, or a list of them, as the JSON value a service answers.
func Raw(t testing.TB, raws ...json.RawMessage) []any {
	out := make([]any, len(raws))
	for i, raw := range raws {
		out[i] = Value(t, raw)
	}
	return out
}
