// Package routereplay sends the Go application, on a real local PostgreSQL store, the HTTP requests the
// TypeScript tests sent the TypeScript application, as the recorder wrote them (routes/testdata/record-http.ts):
// each request starts from the records, session tokens, project secrets and registered values the TypeScript
// request started from, with the clock standing where it stood and a source provider that answers as the
// TypeScript one did, and its outcome — the status, content type and body, every record afterwards and the audit
// entries it wrote — is compared with the TypeScript request's byte for byte, the ids of records both created
// mapped onto each other. It is test support only.
package routereplay

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/access"
	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/application"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/services"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/trackers"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5/pgxpool"
)

// Kinds are the kinds the recorder lists before and after each request.
var Kinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "examples", "policies", "eventConnections", "eventReceipts", "operations", "feedback",
	"reviews", "evolutions", "evaluationCases", "benchmarks", "patternPeriods", "factoryDefinitions",
	"factoryLoopDefinitions", "factoryDrafts", "controlJobs", "runtimeExecutions", "ticketStatuses", "ticketReviews",
	"screens"}

// Fixture is the recorder's output: records and record sets kept once each, and the requests naming them by
// index.
type Fixture struct {
	Records []string           `json:"records"`
	States  []map[string][]int `json:"states"`
	Cases   []Case             `json:"cases"`

	// parsed are the records, each parsed once per fixture (see record); nothing outside this file edits them.
	parsed  sync.Once
	records []record
}

// record is a recorded record as parsed once: its id, project and revision, its JSON in jsjson's form and, for a
// kind whose records Normalized changes, that text normalized for each kind it is listed under.
type record struct {
	id, projectID string
	revision      int64
	text          string
	normalized    map[string]string
}

var (
	// known are the records of every fixture read so far by their text, as recorded and in jsjson's form: a store
	// lists most of them back unchanged after each request, and storeRecords takes those from here instead of
	// parsing them again.
	known sync.Map // string → *record, which no one edits once read
	// signatures are the signatures (see signature) of recorded records, by text, worked out so far.
	signatures sync.Map // string → string
)

// record is the fixture's record at index. The records are parsed on the first call, once per fixture, so the
// replays that list a record set again and again read each record's JSON once; what they answer are strings,
// which no caller can change for another.
func (f *Fixture) record(t testing.TB, index int) *record {
	t.Helper()
	f.parsed.Do(func() {
		records := make([]record, len(f.Records))
		for i, text := range f.Records {
			object := Object(t, []byte(text))
			id, _ := object.String("id")
			projectID, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			records[i] = record{id: id, projectID: projectID, revision: int64(revision), text: string(jsjson.MustStringify(object))}
		}
		for _, state := range f.States {
			for kind, items := range state {
				for _, item := range items {
					r := &records[item]
					if _, done := r.normalized[kind]; done {
						continue
					}
					if r.normalized == nil {
						r.normalized = map[string]string{}
					}
					r.normalized[kind] = Normalized(kind, r.text)
				}
			}
		}
		for i := range records {
			known.Store(f.Records[i], &records[i])
			known.Store(records[i].text, &records[i])
		}
		f.records = records
	})
	if len(f.records) != len(f.Records) {
		t.Fatal("the fixture's records were not read")
	}
	return &f.records[index]
}

// Case is one recorded request.
type Case struct {
	Test    string `json:"test"`
	Route   string `json:"route"`
	Request struct {
		Method  string            `json:"method"`
		URL     string            `json:"url"`
		Headers map[string]string `json:"headers"`
		Payload *string           `json:"payload"`
	} `json:"request"`
	Options struct {
		LongWork    bool     `json:"longWork"`
		WebOrigins  []string `json:"webOrigins"`
		Origins     []string `json:"origins"`
		Concurrency *int     `json:"concurrency"`
	} `json:"options"`
	Now     float64      `json:"now"`
	Source  []SourceCall `json:"source"`
	Secrets []struct {
		ProjectID  string           `json:"projectId"`
		ID         string           `json:"id"`
		Credential store.Credential `json:"credential"`
	} `json:"secrets"`
	Sensitive []string `json:"sensitive"`
	Tokens    []struct {
		Hash      string   `json:"hash"`
		UserID    string   `json:"userId"`
		ExpiresAt *float64 `json:"expiresAt"`
	} `json:"tokens"`
	// History is the project's audit history before an audit read; Revisions every revision of the record a
	// revisions read names, before it.
	History []struct {
		ProjectID string  `json:"projectId"`
		Sequence  float64 `json:"sequence"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"history"`
	Revisions *struct {
		Kind      string            `json:"kind"`
		ProjectID string            `json:"projectId"`
		Records   []json.RawMessage `json:"records"`
	} `json:"revisions"`
	Before int `json:"before"`
	After  int `json:"after"`
	Audits []struct {
		ProjectID string  `json:"projectId"`
		ActorID   string  `json:"actorId"`
		Action    string  `json:"action"`
		TargetID  string  `json:"targetId"`
		At        float64 `json:"at"`
	} `json:"audits"`
	Response struct {
		Status      int     `json:"status"`
		ContentType *string `json:"contentType"`
		Body        string  `json:"body"`
	} `json:"response"`
}

// SourceCall is one call the TypeScript application made on the source port and what the provider answered.
type SourceCall struct {
	Operation  string          `json:"operation"`
	Connection json.RawMessage `json:"connection"`
	Credential json.RawMessage `json:"credential"`
	Input      json.RawMessage `json:"input"`
	Answer     json.RawMessage `json:"answer"`
	Failure    *string         `json:"failure"`
}

var (
	loading sync.Mutex
	loaded  = map[string]*Fixture{}
)

// Path is the recorded fixture of the TypeScript application's requests.
func Path() string {
	return filepath.Join(apitest.Root(), "server", "internal", "api", "routes", "testdata", "typescript-http.json.gz")
}

// Load reads the gzipped fixture once per process.
func Load(t *testing.T) *Fixture {
	t.Helper()
	path := Path()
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

// Skip names why a recorded request is not replayed, or "" to replay it.
type Skip func(c Case) string

// Replay sends every recorded request keep selects through the Go application, one Go subtest per TypeScript
// test, in parallel, each on a store of its own, and compares each outcome with the TypeScript one. skip, when
// given, leaves a request out with its reason (logged, never silent).
func Replay(t *testing.T, f *Fixture, keep func(Case) bool, skip Skip) {
	var order []string
	groups := map[string][]Case{}
	skipped := map[string]int{}
	for _, c := range f.Cases {
		if keep != nil && !keep(c) {
			continue
		}
		if skip != nil {
			if reason := skip(c); reason != "" {
				skipped[c.Route+": "+reason]++
				continue
			}
		}
		if _, ok := groups[c.Test]; !ok {
			order = append(order, c.Test)
		}
		groups[c.Test] = append(groups[c.Test], c)
	}
	if len(skipped) > 0 {
		reasons := make([]string, 0, len(skipped))
		for reason, count := range skipped {
			reasons = append(reasons, fmt.Sprintf("%s (%d)", reason, count))
		}
		sort.Strings(reasons)
		t.Logf("left out:\n%s", strings.Join(reasons, "\n"))
	}
	for _, name := range order {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			db := apitest.NewDatabase(t)
			s := db.Store()
			pool := db.Pool(2)
			t.Cleanup(pool.Close)
			for index, c := range groups[name] {
				t.Run(fmt.Sprintf("%d %s", index, c.Route), func(t *testing.T) { replayOne(t, f, c, s, pool) })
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
			out[kind][r.id] = r.normalized[kind]
		}
	}
	return out
}

// reset empties the store and writes the record set into it as it stands, each record at its revision, with the
// session tokens, secrets and registered values the request started with.
func reset(t *testing.T, f *Fixture, c Case, s *store.Store, pool *pgxpool.Pool) {
	t.Helper()
	ctx := t.Context()
	if _, err := pool.Exec(ctx, "TRUNCATE documents, revisions, audit, secrets, tokens"); err != nil {
		t.Fatal(err)
	}
	settles := settledNotApplied(t, c)
	batch := []string{}
	arguments := []any{}
	for kind, items := range f.States[c.Before] {
		for _, item := range items {
			r := f.record(t, item)
			text := r.text
			if kind == "operations" && r.id == settles {
				text = agedReceipt(t, text, c.Now)
			}
			n := len(arguments)
			batch = append(batch, fmt.Sprintf("($%d,$%d,$%d,$%d,$%d)", n+1, n+2, n+3, n+4, n+5))
			arguments = append(arguments, kind, r.id, r.projectID, r.revision, text)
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
	for _, entry := range c.History {
		if _, err := pool.Exec(ctx, "INSERT INTO audit(sequence,project_id,actor_id,action,target_id,at) VALUES($1,$2,$3,$4,$5,$6)",
			int64(entry.Sequence), entry.ProjectID, entry.ActorID, entry.Action, entry.TargetID, int64(entry.At)); err != nil {
			t.Fatal(err)
		}
	}
	if c.Revisions != nil {
		for _, raw := range c.Revisions.Records {
			object := Object(t, raw)
			id, _ := object.String("id")
			revision, _ := object.Number("revision")
			if _, err := pool.Exec(ctx, "INSERT INTO revisions(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
				c.Revisions.Kind, id, c.Revisions.ProjectID, int64(revision), string(jsjson.MustStringify(object))); err != nil {
				t.Fatal(err)
			}
		}
	}
	for _, token := range c.Tokens {
		var expires any
		if token.ExpiresAt != nil {
			expires = int64(*token.ExpiresAt)
		}
		if _, err := pool.Exec(ctx, "INSERT INTO tokens(hash,user_id,expires_at) VALUES($1,$2,$3)", token.Hash, token.UserID, expires); err != nil {
			t.Fatal(err)
		}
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

// settledNotApplied is the id of the write the recorded request settled as not applied, or "". The TypeScript
// application settled one whose answer was lost at once, which the contract no longer allows (2026-12-24,
// docs/adr/execution/operations/0001-operations.md), so its receipt is replayed old enough to be settled (see
// agedReceipt). Everything else about the request is still compared.
func settledNotApplied(t *testing.T, c Case) string {
	if c.Route != "POST /api/projects/:projectId/operations/:id/settle" || c.Response.Status != 200 || c.Request.Payload == nil {
		return ""
	}
	if outcome, stated := Object(t, []byte(*c.Request.Payload)).String("outcome"); stated && outcome != "not_applied" {
		return ""
	}
	return strings.Split(c.Request.URL, "/")[5]
}

// agedReceipt is the receipt of a write whose answer was lost, last recorded no later than the wait before a
// settlement as not applied requires at now; any other receipt is as it was.
func agedReceipt(t *testing.T, text string, now float64) string {
	receipt := Object(t, []byte(text))
	state, _ := receipt.String("state")
	updated, _ := receipt.Number("updatedAt")
	if state != "unknown" || now-updated >= ports.StoppedAdmissionMS {
		return text
	}
	return string(jsjson.MustStringify(receipt.Set("updatedAt", now-ports.StoppedAdmissionMS)))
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

// World is what one replayed request runs on: the store, the composed services and the application.
type World struct {
	Store    *store.Store
	Services *services.Services
	App      *httpapp.App
	Source   *Source
	Runner   *Runner
	Trackers *Trackers
}

// Start is the application of the recorded request c over the store, which holds the records it started from:
// its options and origins, its clock, a source provider answering the recorded source calls and a runner that
// refuses every call.
func Start(t *testing.T, c Case, s *store.Store) *World {
	t.Helper()
	now := int64(c.Now)
	source := NewSource(t, c.Source)
	runner := &Runner{}
	trackers := NewTrackers(t)
	concurrency := 0
	if c.Options.Concurrency != nil {
		concurrency = *c.Options.Concurrency
	}
	ctx, err := services.NewContext(platform.Dependencies{Store: s, Source: source, Runner: runner, Events: trackers,
		Origins: c.Options.Origins, Concurrency: concurrency, Now: func() int64 { return now }})
	if err != nil {
		t.Fatal(err)
	}
	composed, err := services.New(ctx)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = composed.Close(context.Background()) })
	webOrigins := c.Options.WebOrigins
	app, _ := application.New(httpapp.Options{WebOrigins: webOrigins, Now: func() time.Time { return time.UnixMilli(now) }},
		access.Options{Store: s}, composed, routes.Options{LongWork: c.Options.LongWork})
	return &World{Store: s, Services: composed, App: app, Source: source, Runner: runner, Trackers: trackers}
}

// Request is the recorded request as light-my-request sent it: its headers with the defaults it adds.
func Request(c Case) *httpapp.Request {
	headers := map[string]string{"user-agent": "lightMyRequest", "host": "localhost:80"}
	for name, value := range c.Request.Headers {
		headers[strings.ToLower(name)] = value
	}
	var body []byte
	if c.Request.Payload != nil {
		body = []byte(*c.Request.Payload)
		headers["content-length"] = strconv.Itoa(len(body))
	}
	return &httpapp.Request{Method: c.Request.Method, URL: httpapp.InjectTarget(c.Request.URL), Header: headers, Body: body}
}

func replayOne(t *testing.T, f *Fixture, c Case, s *store.Store, pool *pgxpool.Pool) {
	reset(t, f, c, s, pool)
	w := Start(t, c, s)
	// The services close after the comparison (Start's cleanup): what closing does, such as the runs service's
	// shutdown work, is no part of the request.
	result := w.App.Serve(t.Context(), Request(c))
	if mismatches := w.Source.Mismatches(); len(mismatches) > 0 {
		t.Errorf("source calls:\n%s", strings.Join(mismatches, "\n"))
	}
	if left := w.Source.Left(); len(left) > 0 {
		t.Errorf("source calls TypeScript made and Go did not: %s", strings.Join(left, ", "))
	}
	if calls := w.Trackers.Calls(); calls > 0 {
		t.Errorf("%d tracker calls, TypeScript made none", calls)
	}
	if w.Runner.calls > 0 {
		t.Errorf("%d runner calls, TypeScript made none", w.Runner.calls)
	}
	mapping := expectRecords(t, f, c, s)
	if result.Status != c.Response.Status {
		t.Errorf("status %d, want %d (body %s, want %s)", result.Status, c.Response.Status, result.Body, c.Response.Body)
	}
	contentType, _ := result.Header("content-type")
	if want := c.Response.ContentType; want != nil && contentType != *want {
		t.Errorf("content type %q, want %q", contentType, *want)
	}
	answered := string(result.Body)
	if c.Route == "GET /api/projects/:projectId/dashboard" && result.Status == 200 {
		answered = WithoutTokenLimitShare(t, answered)
	}
	if got, want := NormalizedBody(replaceIDs(answered, mapping)), NormalizedBody(c.Response.Body); got != want {
		t.Errorf("body:\n got %s\nwant %s", got, c.Response.Body)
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
	restored := map[int64]bool{}
	for _, entry := range c.History {
		restored[int64(entry.Sequence)] = true
	}
	for _, id := range projects {
		entries, err := s.History(t.Context(), id, 0, store.PageSize)
		if err != nil {
			t.Fatal(err)
		}
		for _, entry := range entries {
			if restored[entry.Sequence] {
				continue
			}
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
			if r, ok := known.Load(string(raw)); ok {
				if normalized, ok := r.(*record).normalized[kind]; ok {
					out[kind][r.(*record).id] = normalized
					continue
				}
			}
			value := Object(t, raw)
			id, _ := value.String("id")
			out[kind][id] = Normalized(kind, string(jsjson.MustStringify(value)))
		}
	}
	return out
}

// expectRecords compares every record of the store with those the TypeScript request left, the records the Go
// request created mapped to those the TypeScript one created, and answers that mapping.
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
	if _, ok := object.Get("credentialId"); ok {
		object.Set("credentialId", "")
	}
	return string(jsjson.MustStringify(object))
}

// freshIDs maps the ids of the records the Go request created, and the credentials of new connections, to those
// the TypeScript request created: a new record is the TypeScript one that reads the same once both ids are set
// aside and the ids mapped so far are replaced, matched again until nothing more matches; when nothing matches,
// a last one of a kind left on each side is mapped, and matching goes on.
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
	credential := func(object *jsjson.Object) string {
		if connection, ok := object.Object("connection"); ok {
			id, _ := connection.String("credentialId")
			return id
		}
		id, _ := object.String("credentialId")
		return id
	}
	link := func(kind, goID, tsID string) {
		mapping[goID] = tsID
		from := credential(Object(t, []byte(goAfter[kind][goID])))
		to := credential(Object(t, []byte(tsAfter[kind][tsID])))
		if from != to && from != "" {
			mapping[from] = to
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
	// A record both requests changed keeps its id; a credential each sealed anew for it is mapped.
	for kind, records := range tsAfter {
		for id, text := range records {
			if goText, ok := goAfter[kind][id]; ok {
				from := credential(Object(t, []byte(goText)))
				to := credential(Object(t, []byte(text)))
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

// Trackers answer the shipped trackers' declared capabilities, a fixed table both languages read alike, and
// refuse every tracker call: a recorded request reached no tracker.
type Trackers struct {
	shipped *events.Connector
	mu      sync.Mutex
	calls   int
}

var _ platform.EventPort = (*Trackers)(nil)

// NewTrackers is the capabilities of the trackers the installation ships.
func NewTrackers(t testing.TB) *Trackers {
	connector, err := trackers.NewConnector(providerhttp.New(nil, false))
	if err != nil {
		t.Fatal(err)
	}
	return &Trackers{shipped: connector}
}

// Calls is how many tracker calls were refused.
func (e *Trackers) Calls() int {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.calls
}

func (e *Trackers) refuse() error {
	e.mu.Lock()
	e.calls++
	e.mu.Unlock()
	return errors.New("an unexpected tracker call")
}

func (e *Trackers) Capabilities(provider string) events.Capabilities {
	return e.shipped.Capabilities(provider)
}
func (e *Trackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, e.refuse()
}
func (e *Trackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, e.refuse()
}
func (e *Trackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, e.refuse()
}
func (e *Trackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, e.refuse()
}
func (e *Trackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, e.refuse()
}

// Runner refuses every call: a recorded request reached no runner.
type Runner struct {
	mu    sync.Mutex
	calls int
}

var _ runtimeplatform.Runner = (*Runner)(nil)

func (r *Runner) refuse() error {
	r.mu.Lock()
	r.calls++
	r.mu.Unlock()
	return errors.New("an unexpected runner call")
}

func (r *Runner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	return runtimeplatform.ToolReadiness{}, r.refuse()
}
func (r *Runner) Perform(context.Context, any, *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	return nil, r.refuse()
}
func (r *Runner) Assess(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	return nil, r.refuse()
}
func (r *Runner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return nil, r.refuse()
}
func (r *Runner) Recover(context.Context, map[string]bool, runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	return runtimeplatform.Recovery{}, r.refuse()
}

// Source answers each source port call as the TypeScript provider answered the recorded one. Writes are
// answered strictly in the recorded order. A read may also match a later recorded read of the same operation
// and arguments, as long as no recorded write comes before it is taken: reads the Go services make side by side
// may reach the provider in another order than the TypeScript ones did. Every recorded call is taken once.
type Source struct {
	t        testing.TB
	mu       sync.Mutex
	calls    []SourceCall
	taken    []bool
	mismatch []string
}

var _ sourceport.Port = (*Source)(nil)

// NewSource answers the recorded calls.
func NewSource(t testing.TB, calls []SourceCall) *Source {
	return &Source{t: t, calls: calls, taken: make([]bool, len(calls))}
}

// reads are the provider operations that read only.
var reads = map[string]bool{"probe": true, "snapshot": true, "pull": true, "findPull": true, "branchPulls": true,
	"readBranch": true, "containsCommit": true, "verifyReviewer": true, "reviewState": true, "tierComment": true,
	"ciFailures": true}

// Mismatches are the differences between the calls made and the recorded ones, so far.
func (s *Source) Mismatches() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]string(nil), s.mismatch...)
}

// Left are the recorded calls no call took, as "index operation".
func (s *Source) Left() []string {
	s.mu.Lock()
	defer s.mu.Unlock()
	var left []string
	for i, taken := range s.taken {
		if !taken {
			left = append(left, fmt.Sprintf("%d %s", i+1, s.calls[i].Operation))
		}
	}
	return left
}

func (s *Source) take(operation string, credential sourceport.Credential, check func(call SourceCall) string) (*SourceCall, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	first := -1
	for i, taken := range s.taken {
		if !taken {
			first = i
			break
		}
	}
	if first < 0 {
		s.mismatch = append(s.mismatch, fmt.Sprintf("an extra %s call", operation))
		return nil, errors.New("an unexpected source call")
	}
	index := first
	if reads[operation] {
		// The first untaken recorded read of this operation and arguments, before any untaken write.
		for i := first; i < len(s.calls); i++ {
			if s.taken[i] {
				continue
			}
			if !reads[s.calls[i].Operation] {
				break
			}
			if s.calls[i].Operation == operation && check(s.calls[i]) == "" {
				index = i
				break
			}
		}
	}
	s.taken[index] = true
	call := &s.calls[index]
	if call.Operation != operation {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d: %s, TypeScript made %s", index+1, operation, call.Operation))
		return nil, errors.New("an unexpected source call")
	}
	token, _ := Object(s.t, call.Credential).String("token")
	if token != credential.Token {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d %s: credential %q, TypeScript sent %q", index+1, operation, credential.Token, token))
	}
	if problem := check(*call); problem != "" {
		s.mismatch = append(s.mismatch, fmt.Sprintf("call %d %s: %s", index+1, operation, problem))
	}
	if call.Failure != nil {
		if *call.Failure == "thrown" {
			return nil, errors.New("the provider failed")
		}
		return nil, domain.NewError(domain.Code(*call.Failure))
	}
	return call, nil
}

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

func (s *Source) answer(call *SourceCall, out any) {
	if err := json.Unmarshal(call.Answer, out); err != nil {
		s.t.Errorf("recorded %s answer: %v", call.Operation, err)
	}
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
	s.answer(call, &answer)
	return &sourceport.ProbeResult{RepositoryID: answer.RepositoryID, Repository: answer.Repository, BranchSHA: answer.BranchSHA,
		CloneURL: answer.CloneURL, Capabilities: answer.Capabilities, EnforcedChecks: answer.EnforcedChecks}, nil
}

// Snapshot answers the recorded snapshot.
func (s *Source) Snapshot(_ context.Context, _ cstore.SourceConnection, credential sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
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
	s.answer(call, &snapshot)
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
	s.answer(call, &held)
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
	s.answer(call, &answer)
	return &sourceport.ReviewerCheck{Identity: answer.Identity, DisplayName: answer.DisplayName, Person: answer.Person,
		Access: answer.Access, Reasons: answer.Reasons}, nil
}

// Pull answers the recorded pull request read.
func (s *Source) Pull(_ context.Context, _ sourceport.Target, credential sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	call, err := s.take("pull", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) != 1 || inputs[0] != remoteID {
			return fmt.Sprintf("%s, TypeScript read %v", remoteID, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var pull cstore.RemotePull
	s.answer(call, &pull)
	return &pull, nil
}

// FindPull answers the recorded branch's pull request read.
func (s *Source) FindPull(_ context.Context, _ sourceport.Target, credential sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	call, err := s.take("findPull", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) != 1 || inputs[0] != branch {
			return fmt.Sprintf("%s, TypeScript read %v", branch, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var pull *cstore.RemotePull
	s.answer(call, &pull)
	return pull, nil
}

// ReadBranch answers the recorded branch head read.
func (s *Source) ReadBranch(_ context.Context, _ cstore.SourceConnection, credential sourceport.Credential, branch string) (*string, error) {
	call, err := s.take("readBranch", credential, func(call SourceCall) string {
		if inputs := s.inputs(call); len(inputs) != 1 || inputs[0] != branch {
			return fmt.Sprintf("%s, TypeScript read %v", branch, inputs)
		}
		return ""
	})
	if err != nil {
		return nil, err
	}
	var head *string
	s.answer(call, &head)
	return head, nil
}

func (s *Source) unexpected(operation string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.mismatch = append(s.mismatch, "an unrecorded "+operation+" call")
	return errors.New("an unexpected source call")
}

// The operations the recorder leaves out (a request making one is not recorded).

func (s *Source) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	return nil, s.unexpected("branchPulls")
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

// canonical is a JSON value's text with every object's keys sorted.
func canonical(value any) string {
	var b strings.Builder
	var write func(value any)
	write = func(value any) {
		switch v := value.(type) {
		case *jsjson.Object:
			if v == nil {
				b.WriteString("null")
				return
			}
			keys := v.Keys()
			slices.Sort(keys)
			b.WriteByte('{')
			first := true
			for _, key := range keys {
				item, _ := v.Get(key)
				if _, undefined := item.(jsjson.Undefined); undefined {
					continue
				}
				if !first {
					b.WriteByte(',')
				}
				first = false
				b.Write(jsjson.AppendQuote(nil, key))
				b.WriteByte(':')
				write(item)
			}
			b.WriteByte('}')
		case []any:
			b.WriteByte('[')
			for i, item := range v {
				if i > 0 {
					b.WriteByte(',')
				}
				write(item)
			}
			b.WriteByte(']')
		default:
			b.Write(jsjson.MustStringify(v))
		}
	}
	write(value)
	return b.String()
}

func sorted(value any) any {
	out, _ := jsjson.Parse(canonical(value))
	return out
}

// normalize sorts, in place, the provider answers an object keeps whose key order differs between the languages:
// a pull request's or an example's remote (an object), and a receipt's result (JSON text). The Go server writes
// them in the generated type's field order, the TypeScript one in the order its provider listed them (see
// docs/go-migration.md); every other part keeps its order.
func normalize(object *jsjson.Object, remote, result bool) {
	if remote {
		if value, ok := object.Object("remote"); ok {
			object.Set("remote", sorted(value))
		}
	}
	if result {
		if text, ok := object.String("result"); ok {
			if parsed, err := jsjson.Parse(text); err == nil {
				if _, isObject := parsed.(*jsjson.Object); isObject {
					object.Set("result", canonical(parsed))
				}
			}
		}
	}
}

// WithoutTokenLimitShare is a dashboard answer without the share of the product loop's ended requests that their
// token limit stopped, which the dashboard shows beside the loop's tension pair since requests have a token limit:
// the recorded TypeScript answers predate it. The share is there, a number or null.
func WithoutTokenLimitShare(t *testing.T, body string) string {
	t.Helper()
	value, err := jsjson.Parse(body)
	view, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return body
	}
	tension, ok := view.Object("tension")
	if !ok {
		return body
	}
	share, present := tension.Get("productTokenLimitEnded")
	if _, number := share.(float64); !present || (share != nil && !number) {
		t.Fatalf("the dashboard's tension has no token limit share: %s", jsjson.MustStringify(tension))
	}
	// Contract change (projects/evolution, 2026-12-09): beside the factory loop's pair the view shows how its
	// activated improvements were enforced, which the recorded answers predate too; it is there, an object.
	if enforcement, present := tension.Get("factoryEnforcement"); !present {
		t.Fatalf("the dashboard's tension has no enforcement measure: %s", jsjson.MustStringify(tension))
	} else if _, object := enforcement.(*jsjson.Object); !object {
		t.Fatalf("the dashboard's enforcement measure is no object: %s", jsjson.MustStringify(tension))
	}
	trimmed := tension.Clone()
	trimmed.Delete("productTokenLimitEnded")
	trimmed.Delete("factoryEnforcement")
	return string(jsjson.MustStringify(view.Clone().Set("tension", trimmed)))
}

// Normalized is a record's text of the kind with a pull request's or example's remote and a receipt's result in
// sorted key order (see normalize); every other part byte for byte.
func Normalized(kind, text string) string {
	if kind != "pulls" && kind != "examples" && kind != "operations" {
		return text
	}
	value, err := jsjson.Parse(text)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return text
	}
	object = object.Clone()
	normalize(object, kind != "operations", kind == "operations")
	return string(jsjson.MustStringify(object))
}

// NormalizedBody is an answer's text with every pull request's or example's remote (an object member remote of
// an object with an id) and every receipt's result (a JSON-text member result) in sorted key order; every other
// part byte for byte. A body that is no JSON stays as it is.
func NormalizedBody(text string) string {
	value, err := jsjson.Parse(text)
	if err != nil {
		return text
	}
	var walk func(value any) any
	walk = func(value any) any {
		switch v := value.(type) {
		case *jsjson.Object:
			out := v.Clone()
			for _, key := range out.Keys() {
				item, _ := out.Get(key)
				out.Set(key, walk(item))
			}
			_, identified := out.Get("id")
			normalize(out, identified, true)
			return out
		case []any:
			out := make([]any, len(v))
			for i, item := range v {
				out[i] = walk(item)
			}
			return out
		}
		return value
	}
	return string(jsjson.MustStringify(walk(value)))
}
