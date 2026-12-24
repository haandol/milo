package observabilityhandler

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"regexp"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	metrics "github.com/haandol/milo/server/internal/domain/telemetry"

	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/haandol/milo/server/internal/api/apitest"
	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/api/platform/telemetry/telemetrytest"
	"github.com/haandol/milo/server/internal/connectors/events"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// fixture is the recorded TypeScript behavior, testdata/typescript-observability.json.gz: records and record sets
// kept once each, and the calls naming them by index.
type fixture struct {
	Records []string           `json:"records"`
	States  []map[string][]int `json:"states"`
	Cases   []recordedCall     `json:"cases"`
}

// recordedCall is one call the TypeScript tests made on the dashboard or the factory telemetry.
type recordedCall struct {
	Test      string          `json:"test"`
	Service   string          `json:"service"`
	Call      string          `json:"call"`
	Args      json.RawMessage `json:"args"`
	Now       float64         `json:"now"`
	Telemetry struct {
		Enabled bool    `json:"enabled"`
		Region  *string `json:"region"`
	} `json:"telemetry"`
	Emits []struct {
		Batch  json.RawMessage `json:"batch"`
		Failed bool            `json:"failed"`
	} `json:"emits"`
	Queries []struct {
		PromQL string          `json:"promql"`
		Answer json.RawMessage `json:"answer"`
		Failed bool            `json:"failed"`
	} `json:"queries"`
	Flushes       int  `json:"flushes"`
	AlarmsEnabled bool `json:"alarmsEnabled"`
	Alarms        []struct {
		Values json.RawMessage `json:"values"`
		At     float64         `json:"at"`
	} `json:"alarms"`
	Capabilities map[string]json.RawMessage `json:"capabilities"`
	// Before is the record set the call started from; nil for a call that reads no store.
	Before    *int                          `json:"before"`
	Audits    map[string][]store.AuditEntry `json:"audits"`
	Secrets   []recordedSecret              `json:"secrets"`
	Sensitive []string                      `json:"sensitive"`
	Later     json.RawMessage               `json:"later"`
	Result    json.RawMessage               `json:"result"`
	Failure   *string                       `json:"failure"`
}

type recordedSecret struct {
	ID         string           `json:"id"`
	ProjectID  string           `json:"projectId"`
	Credential store.Credential `json:"credential"`
}

var (
	loading sync.Once
	loaded  *fixture
	failed  error
)

func recorded(t *testing.T) *fixture {
	t.Helper()
	loading.Do(func() {
		file, err := os.Open("testdata/typescript-observability.json.gz")
		if err != nil {
			failed = err
			return
		}
		defer file.Close()
		reader, err := gzip.NewReader(file)
		if err != nil {
			failed = err
			return
		}
		data, err := io.ReadAll(reader)
		if err != nil {
			failed = err
			return
		}
		loaded = &fixture{}
		failed = json.Unmarshal(data, loaded)
	})
	if failed != nil {
		t.Fatal(failed)
	}
	return loaded
}

func parse(t testing.TB, raw []byte) any {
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

func stringify(value any) string { return string(jsjson.MustStringify(value)) }

// sorted is a JSON value with every object's keys in code-unit order, for telemetry data whose port types keep
// attributes as maps: the exporter, not the batch, orders what leaves the installation.
func sorted(value any) any {
	switch v := value.(type) {
	case *jsjson.Object:
		keys := v.Keys()
		sort.Strings(keys)
		out := jsjson.NewObject()
		for _, key := range keys {
			item, _ := v.Get(key)
			out.Set(key, sorted(item))
		}
		return out
	case []any:
		out := make([]any, len(v))
		for i, item := range v {
			out[i] = sorted(item)
		}
		return out
	}
	return value
}

// batchJSON is a batch as the TypeScript port receives it: only the members the batch has.
func batchJSON(batch telemetry.Batch) *jsjson.Object {
	out := jsjson.NewObject()
	strings := func(attributes map[string]string) *jsjson.Object {
		object := jsjson.NewObject()
		for key, value := range attributes {
			object.Set(key, value)
		}
		return object
	}
	parent := func(id string) any {
		if id == "" {
			return nil
		}
		return id
	}
	if batch.Points != nil {
		points := make([]any, len(batch.Points))
		for i, point := range batch.Points {
			points[i] = jsjson.Obj("name", point.Name, "kind", string(point.Kind), "value", point.Value,
				"attributes", strings(point.Attributes), "at", point.At)
		}
		out.Set("points", points)
	}
	if batch.Spans != nil {
		spans := make([]any, len(batch.Spans))
		for i, span := range batch.Spans {
			spans[i] = jsjson.Obj("traceId", span.TraceID, "spanId", span.SpanID, "parentSpanId", parent(span.ParentSpanID),
				"name", span.Name, "start", span.Start, "end", span.End, "attributes", strings(span.Attributes), "failed", span.Failed)
		}
		out.Set("spans", spans)
	}
	if batch.AgentSpans != nil {
		spans := make([]any, len(batch.AgentSpans))
		for i, span := range batch.AgentSpans {
			attributes := jsjson.NewObject()
			for key, value := range span.Attributes {
				if n, ok := value.(int); ok {
					value = float64(n)
				}
				attributes.Set(key, value)
			}
			spans[i] = jsjson.Obj("traceId", span.TraceID, "spanId", span.SpanID, "parentSpanId", parent(span.ParentSpanID),
				"name", span.Name, "kind", string(span.Kind), "start", span.Start, "end", span.End, "attributes", attributes,
				"failed", span.Failed)
		}
		out.Set("agentSpans", spans)
	}
	return out
}

// replayPort is the telemetry port as the TypeScript call found it: whether it exports, its Region, and each
// query's answer; an emit or query the TypeScript port failed fails (panics) here too. It records what the Go
// call emitted, queried and flushed.
type replayPort struct {
	t       *testing.T
	c       recordedCall
	mu      sync.Mutex
	emitted []telemetry.Batch
	asked   []string
	flushes int
}

func (p *replayPort) Enabled() bool { return p.c.Telemetry.Enabled }
func (p *replayPort) Region() string {
	if p.c.Telemetry.Region == nil {
		return ""
	}
	return *p.c.Telemetry.Region
}

func (p *replayPort) Emit(batch telemetry.Batch) {
	p.mu.Lock()
	index := len(p.emitted)
	p.emitted = append(p.emitted, batch)
	p.mu.Unlock()
	if index < len(p.c.Emits) && p.c.Emits[index].Failed {
		panic("provider said: AccessDenied for arn:aws:iam::123:role/secret")
	}
}

func (p *replayPort) Flush() {
	p.mu.Lock()
	p.flushes++
	p.mu.Unlock()
}

func (p *replayPort) Query(_ context.Context, promql string) telemetry.Value {
	p.mu.Lock()
	p.asked = append(p.asked, promql)
	p.mu.Unlock()
	// Live CloudWatch rejects a range selector over a day; so does the replay.
	if _, long := telemetrytest.LongRange(promql); long {
		return telemetry.Value{Reason: "CloudWatch 지표 조회가 거절되었습니다 (400)."}
	}
	for _, query := range p.c.Queries {
		if query.PromQL != promql {
			continue
		}
		if query.Failed {
			panic("unavailable")
		}
		var answer struct {
			Value  *float64 `json:"value"`
			Reason *string  `json:"reason"`
		}
		if err := json.Unmarshal(query.Answer, &answer); err != nil {
			p.t.Fatal(err)
		}
		value := telemetry.Value{Value: answer.Value}
		if answer.Reason != nil {
			value.Reason = *answer.Reason
		}
		return value
	}
	return telemetry.Value{Reason: "an unrecorded query"}
}

var recordedProject = regexp.MustCompile(`"milo\.project\.id"="([A-Za-z0-9-]+)"`)

// asQueriedNow is the query the Go server asks for one the TypeScript server was recorded asking. The recorded
// CI first-pass query read the week through one seven-day range, which live CloudWatch rejects (`Range selector
// 604800000ms exceeds 86400000ms limit`), so that value could never be read. The Go server counts the same seven
// days one day at a time (the value's definition in ADR platform/observability is unchanged), so that recorded
// query, exactly as the TypeScript server wrote it, is replayed as the Go query of the same project. Every other
// query is replayed as recorded.
func asQueriedNow(recorded string) string {
	match := recordedProject.FindStringSubmatch(recorded)
	if match == nil {
		return recorded
	}
	of := func(extra string) string {
		return `{"` + metrics.MetricFirstRound + `","milo.project.id"="` + match[1] + `"` + extra + `}`
	}
	typescript := `(sum(sum_over_time(` + of(`,"milo.outcome"="passed"`) + `[7d])) or (0 * sum(sum_over_time(` + of("") +
		`[7d])))) / sum(sum_over_time(` + of("") + `[7d]))`
	if recorded != typescript {
		return recorded
	}
	return metricQueries(match[1], "")[3][1]
}

// trackers answer the tracker capabilities the TypeScript call read, and note the providers asked.
type trackers struct {
	t        *testing.T
	declared map[string]json.RawMessage
	mu       sync.Mutex
	asked    map[string]bool
}

func (r *trackers) Capabilities(provider string) events.Capabilities {
	r.mu.Lock()
	r.asked[provider] = true
	r.mu.Unlock()
	raw, ok := r.declared[provider]
	if !ok {
		return events.NoCapabilities
	}
	var flags struct {
		Creatable, Intake, Poll, Tickets, Reread bool
		WriteBack                                bool `json:"writeBack"`
		LabelProgress                            bool `json:"labelProgress"`
		TicketReviewSection                      bool `json:"ticketReviewSection"`
		TicketReviewLabel                        bool `json:"ticketReviewLabel"`
	}
	if err := json.Unmarshal(raw, &flags); err != nil {
		r.t.Fatal(err)
	}
	return events.Capabilities{Creatable: flags.Creatable, Intake: flags.Intake, Poll: flags.Poll,
		Tickets: flags.Tickets, Reread: flags.Reread, WriteBack: flags.WriteBack, LabelProgress: flags.LabelProgress,
		TicketReviewSection: flags.TicketReviewSection, TicketReviewLabel: flags.TicketReviewLabel}
}

var errUnexpected = errors.New("the dashboard makes no tracker call")

func (r *trackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, errUnexpected
}
func (r *trackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, errUnexpected
}
func (r *trackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, errUnexpected
}
func (r *trackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, errUnexpected
}
func (r *trackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, errUnexpected
}

// alarms is the alarm metrics sink of the calls that recorded alarm metrics; those calls run one at a time.
var alarms struct {
	mu    sync.Mutex
	lines []string
}

const alarmNamespace = "milo"

// world is one test's store, which each of its calls resets to the records it started from.
type world struct {
	store *store.Store
	pool  *pgxpool.Pool
}

func newWorld(t *testing.T) *world {
	db := apitest.NewDatabase(t)
	s := db.Store()
	pool := db.Pool(2)
	t.Cleanup(pool.Close)
	return &world{store: s, pool: pool}
}

// reset empties the store and writes the record set the call started from, each record at its revision, the
// project audit entries the call read, and the secrets and registered values it started with.
func (w *world) reset(t *testing.T, f *fixture, c recordedCall) {
	ctx := t.Context()
	if _, err := w.pool.Exec(ctx, "TRUNCATE documents, revisions, audit, secrets"); err != nil {
		t.Fatal(err)
	}
	for kind, items := range f.States[*c.Before] {
		for _, index := range items {
			object := parse(t, []byte(f.Records[index])).(*jsjson.Object)
			id, _ := object.String("id")
			project, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			body := stringify(object)
			for _, table := range []string{"documents", "revisions"} {
				if _, err := w.pool.Exec(ctx, "INSERT INTO "+table+"(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5)",
					kind, id, project, int64(revision), body); err != nil {
					t.Fatal(err)
				}
			}
		}
	}
	for project, entries := range c.Audits {
		for _, entry := range entries {
			if _, err := w.pool.Exec(ctx, "INSERT INTO audit(sequence,project_id,actor_id,action,target_id,at) VALUES($1,$2,$3,$4,$5,$6)",
				entry.Sequence, project, entry.ActorID, entry.Action, entry.TargetID, entry.At); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := w.store.Atomic(ctx, func(ctx context.Context) error {
		for _, secret := range c.Secrets {
			if err := w.store.SaveSecret(ctx, secret.ProjectID, secret.ID, secret.Credential); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	for _, value := range c.Sensitive {
		w.store.RegisterSensitiveValue(value)
	}
}

// documents are every document of the store, to show a call changed none.
func (w *world) documents(t *testing.T) string {
	var out []string
	rows, err := w.pool.Query(t.Context(), "SELECT kind, id, revision, body FROM documents ORDER BY kind, id")
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	for rows.Next() {
		var kind, id, body string
		var revision int64
		if err := rows.Scan(&kind, &id, &revision, &body); err != nil {
			t.Fatal(err)
		}
		out = append(out, fmt.Sprintf("%s %s %d %s", kind, id, revision, body))
	}
	return strings.Join(out, "\n")
}

func decodeArg[T any](t *testing.T, kind string, value any) *T {
	t.Helper()
	var out T
	if err := cstore.Decode(kind, jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return &out
}

// agentMessageKeys reports the agent-span attributes that hold a call's messages or say how many it shows.
func agentMessageKeys(key string) bool {
	return key == "milo.messages" || key == "gen_ai.input.messages" || key == "gen_ai.output.messages" ||
		strings.HasPrefix(key, "milo.messages.input.") || strings.HasPrefix(key, "milo.messages.output.")
}

// withoutTokenLimitShare is a dashboard view without the share of the product loop's ended requests that their
// token limit stopped, which the view shows beside the loop's tension pair since requests have a token limit: the
// recorded TypeScript views predate it. The share is there, a number or null.
func withoutTokenLimitShare(t *testing.T, view *jsjson.Object) *jsjson.Object {
	t.Helper()
	tension, ok := view.Object("tension")
	if !ok {
		return view
	}
	share, present := tension.Get("productTokenLimitEnded")
	if _, number := share.(float64); !present || (share != nil && !number) {
		t.Fatalf("the view's tension has no token limit share: %s", stringify(tension))
	}
	// Contract change (projects/evolution, 2026-12-09): beside the factory loop's pair the view shows how its
	// activated improvements were enforced, which the recorded answers predate too; it is there, an object.
	if enforcement, present := tension.Get("factoryEnforcement"); !present {
		t.Fatalf("the view's tension has no enforcement measure: %s", jsjson.MustStringify(tension))
	} else if _, object := enforcement.(*jsjson.Object); !object {
		t.Fatalf("the view's enforcement measure is no object: %s", jsjson.MustStringify(tension))
	}
	trimmed := tension.Clone()
	trimmed.Delete("productTokenLimitEnded")
	trimmed.Delete("factoryEnforcement")
	return view.Clone().Set("tension", trimmed)
}

// withoutDailyTokens is an alarm metrics line without the installation's daily tokens and their cap, which every
// scheduled dispatcher pass records since the installation has a daily token cap: the recorded TypeScript lines
// predate them. A snapshot's line has both.
func withoutDailyTokens(t *testing.T, line string, snapshot bool) string {
	t.Helper()
	document, ok := parse(t, []byte(line)).(*jsjson.Object)
	if !ok {
		t.Fatalf("alarm metrics line %s", line)
	}
	names := []string{"DailyTokens", "DailyTokenLimit"}
	for _, name := range names {
		if _, present := document.Get(name); present != snapshot {
			t.Fatalf("alarm metrics line %s: %s present %v", line, name, present)
		}
		document.Delete(name)
	}
	aws, _ := document.Object("_aws")
	listed, _ := aws.Get("CloudWatchMetrics")
	definitions := listed.([]any)[0].(*jsjson.Object)
	named, _ := definitions.Get("Metrics")
	var kept []any
	for _, metric := range named.([]any) {
		if name, _ := metric.(*jsjson.Object).String("Name"); !slices.Contains(names, name) {
			kept = append(kept, metric)
		}
	}
	definitions.Set("Metrics", kept)
	return stringify(document)
}

// withoutAgentMessages is a batch without its agent spans' message attributes. The recorded TypeScript batches
// carried message content there; agent traces now carry message metadata only (platform/observability ADR,
// 2026-12-08), so the rest of every emitted batch, its metrics, spans and every other agent-span attribute, is
// compared byte for byte, and metadataOnly checks the message attributes in their place.
func withoutAgentMessages(value any) any {
	batch, _ := value.(*jsjson.Object)
	if batch == nil {
		return value
	}
	spans, _ := batch.Get("agentSpans")
	list, _ := spans.([]any)
	for _, span := range list {
		attributes, _ := span.(*jsjson.Object).Object("attributes")
		for _, key := range attributes.Keys() {
			if agentMessageKeys(key) {
				attributes.Delete(key)
			}
		}
	}
	return batch
}

// withoutRunRoot is an emitted batch as it was before a run had a root span (platform/observability ADR,
// 2026-12-08: one root span per run): without the run's root span and its count among the spans exported, and
// with the run's segment and `invoke_agent` spans that hang under the root as roots of their own. The recorded
// TypeScript calls made every such span a root and sent no run root, so the rest of each batch is still compared
// byte for byte; it fails unless every span of the run that is not the root hangs under the root or under another
// span of the round. run_root_test.go tests the root itself.
func withoutRunRoot(t *testing.T, batch *jsjson.Object, runID string) *jsjson.Object {
	t.Helper()
	root := observabilitydomain.RunRootSpanID(runID)
	removed := 0.0
	if value, ok := batch.Get("spans"); ok {
		var kept []any
		for _, span := range value.([]any) {
			object := span.(*jsjson.Object)
			id, _ := object.String("spanId")
			parent, _ := object.Get("parentSpanId")
			switch {
			case id == root:
				if parent != nil {
					t.Fatalf("the run's root has a parent: %s", stringify(object))
				}
				removed++
				continue
			case parent != root:
				t.Fatalf("a segment span of the run is not under its root: %s", stringify(object))
			}
			object.Set("parentSpanId", nil)
			kept = append(kept, object)
		}
		if len(kept) == 0 {
			batch.Delete("spans")
		} else {
			batch.Set("spans", kept)
		}
	}
	if value, ok := batch.Get("agentSpans"); ok {
		for _, span := range value.([]any) {
			object := span.(*jsjson.Object)
			name, _ := object.String("name")
			parent, _ := object.Get("parentSpanId")
			if strings.HasPrefix(name, "invoke_agent ") {
				if parent != root {
					t.Fatalf("a round of the run is not under its root: %s", stringify(object))
				}
				object.Set("parentSpanId", nil)
			}
		}
	}
	if removed > 0 {
		value, _ := batch.Get("points")
		var kept []any
		for _, point := range value.([]any) {
			object := point.(*jsjson.Object)
			if name, _ := object.String("name"); name == metrics.MetricSpans {
				count, _ := object.Number("value")
				if count -= removed; count <= 0 {
					continue
				}
				object.Set("value", count)
			}
			kept = append(kept, object)
		}
		if kept == nil {
			kept = []any{}
		}
		batch.Set("points", kept)
	}
	return batch
}

// metadataOnly fails when an emitted agent span's message attribute holds anything but message metadata: no
// text, tool argument or tool answer.
func metadataOnly(t *testing.T, batch *jsjson.Object) {
	t.Helper()
	allowed := map[string]bool{"type": true, "id": true, "name": true, "length": true, "files": true, "omitted_files": true, "exit_code": true}
	spans, _ := batch.Get("agentSpans")
	list, _ := spans.([]any)
	for _, span := range list {
		attributes, _ := span.(*jsjson.Object).Object("attributes")
		for _, key := range []string{"gen_ai.input.messages", "gen_ai.output.messages"} {
			text, ok := attributes.String(key)
			if !ok {
				continue
			}
			messages, err := jsjson.Parse(text)
			if err != nil {
				t.Fatalf("%s is not JSON: %v", key, err)
			}
			for _, message := range messages.([]any) {
				parts, _ := message.(*jsjson.Object).Get("parts")
				for _, part := range parts.([]any) {
					for _, field := range part.(*jsjson.Object).Keys() {
						if !allowed[field] {
							t.Fatalf("%s carries %q: %s", key, field, text)
						}
					}
				}
			}
		}
		for _, key := range attributes.Keys() {
			if agentMessageKeys(key) && key != "milo.messages" && key != "gen_ai.input.messages" && key != "gen_ai.output.messages" {
				t.Fatalf("an agent span carries %s", key)
			}
		}
	}
}

// metadataRound is a recorded round as the runtime records it now: each message part's length in place of its
// text, argument or answer, and a call without messages marked so (platform/observability ADR, 2026-12-08).
func metadataRound(t *testing.T, value any) any {
	t.Helper()
	round, err := jsjson.Parse(string(jsjson.MustStringify(value)))
	if err != nil {
		t.Fatal(err)
	}
	calls, _ := round.(*jsjson.Object).Get("calls")
	list, _ := calls.([]any)
	for _, call := range list {
		record := call.(*jsjson.Object)
		if omitted, ok := record.Get("contentOmitted"); ok {
			record.Delete("contentOmitted")
			record.Set("messagesOmitted", omitted)
		}
		for _, side := range []string{"input", "output"} {
			messages, _ := record.Get(side)
			sideList, _ := messages.([]any)
			for _, message := range sideList {
				parts, _ := message.(*jsjson.Object).Get("parts")
				partList, _ := parts.([]any)
				for _, part := range partList {
					fields := part.(*jsjson.Object)
					for _, key := range []string{"content", "arguments", "response"} {
						if text, ok := fields.String(key); ok {
							fields.Delete(key)
							fields.Set("length", float64(jsjson.Length(text)))
						}
					}
				}
			}
		}
	}
	return round
}

func modelRound(t *testing.T, value any) runtimeplatform.ModelCallRound {
	t.Helper()
	value = metadataRound(t, value)
	var round struct {
		WorkID      string         `json:"workId"`
		Model       *string        `json:"model"`
		Calls       []rt.ModelCall `json:"calls"`
		Interrupted bool           `json:"interrupted"`
	}
	if err := json.Unmarshal(jsjson.MustStringify(value), &round); err != nil {
		t.Fatal(err)
	}
	return runtimeplatform.ModelCallRound{WorkID: round.WorkID, Model: round.Model, Calls: round.Calls, Interrupted: round.Interrupted}
}

func member(object *jsjson.Object, key string) any {
	value, _ := object.Get(key)
	return value
}

// replay makes the recorded call on the Go services, over the world (nil for a call that reads no store), and
// compares its answer or failure, what it emitted, queried, flushed and recorded as alarm metrics, the tracker
// capabilities it read and, for a call that reads the store, that no record changed.
func replay(t *testing.T, f *fixture, c recordedCall, w *world) {
	port := &replayPort{t: t, c: c}
	tracked := &trackers{t: t, declared: c.Capabilities, asked: map[string]bool{}}
	now := int64(c.Now)
	dependencies := platform.Dependencies{Now: func() int64 { return now }, Telemetry: port, Events: tracked}
	var before string
	if w != nil {
		w.reset(t, f, c)
		dependencies.Store = w.store
		before = w.documents(t)
	}
	ctx, err := platform.NewContext(dependencies)
	if err != nil {
		t.Fatal(err)
	}
	if c.AlarmsEnabled {
		alarms.lines = nil
		metrics.ConfigureAlarmMetrics(&metrics.AlarmMetricsSink{Namespace: alarmNamespace,
			Write: func(line string) { alarms.lines = append(alarms.lines, line) }})
		defer metrics.ConfigureAlarmMetrics(nil)
	}
	args, _ := parse(t, c.Args).(*jsjson.Object)
	dashboard := NewDashboard(ctx)
	factory := NewFactoryTelemetry(ctx)
	var result any
	switch c.Call {
	case "view", "state", "metrics":
		actor := decodeArg[cstore.User](t, "users", member(args, "actor"))
		projectID, _ := args.String("projectId")
		var answer *jsjson.Object
		switch c.Call {
		case "view":
			answer, err = dashboard.View(t.Context(), actor, projectID)
		case "state":
			answer, err = dashboard.State(t.Context(), actor, projectID)
		default:
			answer, err = dashboard.Metrics(t.Context(), actor, projectID)
		}
		if c.Call == "view" && err == nil {
			answer = withoutTokenLimitShare(t, answer)
		}
		result = answer
	case "runEnded":
		run := decodeArg[cstore.RunsClass](t, "runs", member(args, "run"))
		var started *float64
		if value, ok := member(args, "started").(float64); ok {
			started = &value
		}
		earlier, _ := args.Number("earlierRounds")
		ended, _ := member(args, "ended").(bool)
		first, _ := member(args, "firstEnd").(bool)
		factory.RunEnded(run, started, earlier, ended, first)
	case "merged":
		factory.Merged(decodeArg[cstore.PullsClass](t, "pulls", member(args, "pull")))
	case "roundRecorded":
		err = factory.RoundRecorded(t.Context(), decodeArg[cstore.RunsClass](t, "runs", member(args, "run")),
			modelRound(t, member(args, "round")))
	case "validationRound":
		policy := member(args, "policy").(*jsjson.Object)
		id, _ := policy.String("id")
		project, _ := policy.String("projectId")
		revision, _ := policy.Number("revision")
		var examples []string
		for _, item := range member(args, "exampleIds").([]any) {
			examples = append(examples, item.(string))
		}
		err = factory.ValidationRound(t.Context(), project, id, revision, examples, modelRound(t, member(args, "round")))
	case "snapshot":
		snapshots := member(args, "snapshots").(*jsjson.Object)
		for _, key := range snapshots.Keys() {
			at, _ := snapshots.Number(key)
			factory.snapshots[key] = int64(at)
		}
		err = factory.Snapshot(t.Context())
		later := member(parse(t, c.Later).(*jsjson.Object), "snapshots").(*jsjson.Object)
		got := jsjson.NewObject()
		keys := make([]string, 0, len(factory.snapshots))
		for key := range factory.snapshots {
			keys = append(keys, key)
		}
		sort.Strings(keys)
		for _, key := range keys {
			got.Set(key, float64(factory.snapshots[key]))
		}
		if a, b := stringify(sorted(got)), stringify(sorted(later)); a != b {
			t.Errorf("gauges last queued:\n got %s\nwant %s", a, b)
		}
	case "alarmSnapshot":
		err = factory.AlarmSnapshot(t.Context())
	default:
		t.Fatalf("no Go call for %s", c.Call)
	}
	if c.Failure != nil {
		var public *domain.Error
		if !errors.As(err, &public) || string(public.Code) != *c.Failure {
			t.Fatalf("failure = %v, want %s", err, *c.Failure)
		}
	} else if err != nil {
		t.Fatalf("failure = %v, want none", err)
	} else if result != nil {
		if got, want := stringify(result), stringify(parse(t, c.Result)); got != want {
			t.Errorf("answer:\n got %s\nwant %s", got, want)
		}
	}
	// A run's spans hang under its root span now; the recorded calls predate it (see withoutRunRoot).
	var runID string
	if c.Call == "runEnded" || c.Call == "roundRecorded" {
		runID, _ = member(args, "run").(*jsjson.Object).String("id")
	}
	var got, want []string
	for _, batch := range port.emitted {
		emitted := batchJSON(batch)
		metadataOnly(t, emitted)
		if runID != "" {
			emitted = withoutRunRoot(t, emitted, runID)
		}
		got = append(got, stringify(sorted(withoutAgentMessages(emitted))))
	}
	for _, emit := range c.Emits {
		want = append(want, stringify(sorted(withoutAgentMessages(parse(t, emit.Batch)))))
	}
	if !slices.Equal(got, want) {
		t.Errorf("emitted:\n got %s\nwant %s", strings.Join(got, "\n    "), strings.Join(want, "\n    "))
	}
	var asked []string
	for _, query := range c.Queries {
		asked = append(asked, query.PromQL)
	}
	slices.Sort(asked)
	slices.Sort(port.asked)
	if !slices.Equal(port.asked, asked) {
		t.Errorf("queries:\n got %q\nwant %q", port.asked, asked)
	}
	if port.flushes != c.Flushes {
		t.Errorf("flushes %d, want %d", port.flushes, c.Flushes)
	}
	var lines, wantLines []string
	for _, line := range alarms.lines {
		lines = append(lines, withoutDailyTokens(t, line, c.Call == "alarmSnapshot"))
	}
	if !c.AlarmsEnabled {
		lines = nil
	}
	for _, alarm := range c.Alarms {
		values := parse(t, alarm.Values).(*jsjson.Object)
		var recorded metrics.AlarmMetricValues
		for _, key := range values.Keys() {
			value, _ := values.Number(key)
			recorded = append(recorded, metrics.AlarmMetricValue{Metric: metrics.AlarmMetric(key), Value: value})
		}
		if document := metrics.AlarmMetricsDocument(alarmNamespace, recorded, alarm.At); document != nil {
			wantLines = append(wantLines, stringify(document))
		}
	}
	if !slices.Equal(lines, wantLines) {
		t.Errorf("alarm metrics:\n got %q\nwant %q", lines, wantLines)
	}
	var providers, wantProviders []string
	for provider := range tracked.asked {
		providers = append(providers, provider)
	}
	for provider := range c.Capabilities {
		wantProviders = append(wantProviders, provider)
	}
	slices.Sort(providers)
	slices.Sort(wantProviders)
	if !slices.Equal(providers, wantProviders) {
		t.Errorf("tracker capabilities read for %q, TypeScript read %q", providers, wantProviders)
	}
	if w != nil {
		if after := w.documents(t); after != before {
			t.Errorf("the call changed records")
		}
	}
}

// replayAll replays the recorded calls keep selects, one subtest per TypeScript test, each on a store of its own
// when its calls read one; parallel says whether the tests run at once (calls that record alarm metrics share the
// process's sink and run one at a time).
func replayAll(t *testing.T, keep func(recordedCall) bool, parallel bool) {
	f := recorded(t)
	var order []string
	groups := map[string][]recordedCall{}
	for _, c := range f.Cases {
		if !keep(c) {
			continue
		}
		c.Queries = slices.Clone(c.Queries)
		for i := range c.Queries {
			c.Queries[i].PromQL = asQueriedNow(c.Queries[i].PromQL)
		}
		if _, ok := groups[c.Test]; !ok {
			order = append(order, c.Test)
		}
		groups[c.Test] = append(groups[c.Test], c)
	}
	if len(order) == 0 {
		t.Fatal("no recorded call")
	}
	for _, name := range order {
		t.Run(name, func(t *testing.T) {
			if parallel {
				t.Parallel()
			}
			var w *world
			for index, c := range groups[name] {
				if c.Before != nil && w == nil {
					w = newWorld(t)
				}
				t.Run(fmt.Sprintf("%d %s", index, c.Call), func(t *testing.T) {
					if c.Before == nil {
						replay(t, f, c, nil)
					} else {
						replay(t, f, c, w)
					}
				})
			}
		})
	}
}

// TestDashboardAsTypeScript makes every dashboard call the TypeScript tests made (testdata/
// typescript-observability.json.gz) on the Go dashboard, on a store holding the records, audit entries and
// secrets the TypeScript call started from, and compares its answer or failure byte for byte, the queries it
// made and that it changed no record.
func TestDashboardAsTypeScript(t *testing.T) {
	replayAll(t, func(c recordedCall) bool { return c.Service == "dashboard" && !c.AlarmsEnabled }, true)
}

// TestFactoryTelemetryAsTypeScript makes every factory telemetry call the TypeScript tests made on the Go factory
// telemetry with the same clock, telemetry port and records, and compares what it emitted (the metric names,
// kinds, values, attributes and times, the spans and the agent traces), flushed and answered.
func TestFactoryTelemetryAsTypeScript(t *testing.T) {
	replayAll(t, func(c recordedCall) bool { return c.Service == "telemetry" && !c.AlarmsEnabled }, true)
}

// TestAlarmMetricsAsTypeScript replays the calls that recorded alarm metrics where a sink was configured, one
// at a time, and compares the Embedded Metric Format lines they wrote as well.
func TestAlarmMetricsAsTypeScript(t *testing.T) {
	replayAll(t, func(c recordedCall) bool { return c.AlarmsEnabled }, false)
}
