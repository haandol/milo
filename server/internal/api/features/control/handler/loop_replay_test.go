package controlhandler

import (
	"compress/gzip"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"slices"
	"sort"
	"strings"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/factory"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5"
)

// lpFixture is what the TypeScript control loop did when the TypeScript tests drove it: each call with the loop's
// state and the records it started from, every call it made on the services it drives with what that call answered
// and wrote, what the source provider, the runner, the trackers and the lease check answered the loop itself, and
// what the loop wrote itself: the recorded TypeScript behavior, testdata/typescript-control-loop.json.gz.
var lpFixture = sync.OnceValue(func() *jsjson.Object {
	file, err := os.Open("testdata/typescript-control-loop.json.gz")
	if err != nil {
		panic(err)
	}
	defer file.Close()
	reader, err := gzip.NewReader(file)
	if err != nil {
		panic(err)
	}
	raw, err := io.ReadAll(reader)
	if err != nil {
		panic(err)
	}
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return value.(*jsjson.Object)
})

// lpKinds are the kinds a recorded call starts from, in testdata/typescript-control-loop.json.gz.
var lpKinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "examples", "policies", "operations", "feedback", "reviews", "evolutions",
	"evaluationCases", "benchmarks", "patternPeriods", "factoryDefinitions", "factoryLoopDefinitions", "factoryDrafts",
	"controlJobs", "ticketStatuses", "ticketReviews", "eventConnections", "eventReceipts"}

func lpAt(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

func lpList(value any, path ...string) []any {
	items, _ := lpAt(value, path...).([]any)
	return items
}

func lpText(value any, path ...string) string {
	s, _ := lpAt(value, path...).(string)
	return s
}

func lpNumber(value any, path ...string) float64 {
	n, _ := lpAt(value, path...).(float64)
	return n
}

func lpBool(value any, path ...string) bool {
	b, _ := lpAt(value, path...).(bool)
	return b
}

func lpJSON(value any) string { return string(jsjson.MustStringify(value)) }

// lpCanonical is a JSON value's text with every object's keys sorted, undefined members left out.
func lpCanonical(value any) string {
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
		case jsjson.Undefined:
			b.WriteString("null")
		default:
			b.Write(jsjson.MustStringify(v))
		}
	}
	write(value)
	return b.String()
}

func lpDecoded[T any](t testing.TB, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// lpRecord is the record text of a recorded index.
func lpRecord(index any) string {
	return lpList(lpFixture(), "records")[int(index.(float64))].(string)
}

// lpState is a recorded record set by kind and id, each record as its JSON text.
func lpState(index any) map[string]map[string]string {
	set := map[string]map[string]string{}
	object := lpList(lpFixture(), "states")[int(index.(float64))].(*jsjson.Object)
	for _, kind := range object.Keys() {
		set[kind] = map[string]string{}
		for _, item := range lpList(object, kind) {
			body := lpRecord(item)
			value, _ := jsjson.Parse(body)
			set[kind][lpText(value, "id")] = body
		}
	}
	return set
}

// lpEntry is one recorded service or port call, answered at most once.
type lpEntry struct {
	entry *jsjson.Object
	used  bool
}

// loopWorld is what one replayed call runs on: a store of the test's own holding the records the recorded call
// started from with the project credentials and registered values, a context over it whose clock stands at the
// call's time and moves to each recorded answer's, the recorded source provider, runner, trackers and lease
// checks, and services that answer each call as the TypeScript service answered it and write what it wrote.
type loopWorld struct {
	t     *testing.T
	item  *jsjson.Object
	db    *apitest.Database
	store *store.Store
	ctx   *platform.Context
	loop  *Loop
	// automation is the Go review automation over the same store, which answers the reads the loop decides by
	// as the TypeScript service did.
	automation *automation.Automation

	mu       sync.Mutex
	now      int64
	services []*lpEntry
	ports    []*lpEntry
	calls    []string
	missed   []string
	controls []string
	checked  int
}

func (w *loopWorld) note(format string, args ...any) {
	w.mu.Lock()
	w.missed = append(w.missed, fmt.Sprintf(format, args...))
	w.mu.Unlock()
}

func (w *loopWorld) clock() int64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.now
}

// setClock moves the clock to when a recorded answer came; answers of calls made side by side come in any order,
// so it never moves back.
func (w *loopWorld) setClock(entry *jsjson.Object) {
	if now, ok := lpAt(entry, "now").(float64); ok {
		w.mu.Lock()
		w.now = max(w.now, int64(now))
		w.mu.Unlock()
	}
}

// guard answers each lease check the loop makes as the TypeScript one was answered, in order.
func (w *loopWorld) guard(context.Context) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.checked >= len(w.controls) {
		w.missed = append(w.missed, "a lease check the TypeScript loop did not make")
		return nil
	}
	answer := w.controls[w.checked]
	w.checked++
	if answer == "ok" {
		return nil
	}
	return domain.NewError(domain.Code(answer))
}

// lpSeed writes every record of a set at its recorded revision, as its current revision.
func lpSeed(t *testing.T, db *apitest.Database, set map[string]map[string]string) {
	t.Helper()
	pool := db.Pool(1)
	defer pool.Close()
	batch := &pgx.Batch{}
	for kind, bodies := range set {
		for id, body := range bodies {
			value, _ := jsjson.Parse(body)
			batch.Queue("INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5)", kind, id,
				lpText(value, "projectId"), int64(lpNumber(value, "revision")), body)
			batch.Queue("INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5)", kind, id,
				int64(lpNumber(value, "revision")), lpText(value, "projectId"), body)
		}
	}
	if err := pool.SendBatch(t.Context(), batch).Close(); err != nil {
		t.Fatal(err)
	}
}

// apply writes what a recorded service or port call wrote: its records as they were stored, its audit entries
// and the memberships it removed.
func (w *loopWorld) apply(writes []any) {
	if len(writes) == 0 {
		return
	}
	pool := w.db.Pool(1)
	defer pool.Close()
	batch := &pgx.Batch{}
	var audits []any
	for _, write := range writes {
		switch {
		case lpAt(write, "record") != nil:
			body := lpRecord(lpAt(write, "record"))
			value, _ := jsjson.Parse(body)
			kind, id, projectID, revision := lpText(write, "kind"), lpText(value, "id"), lpText(value, "projectId"), int64(lpNumber(value, "revision"))
			batch.Queue("INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5) "+
				"ON CONFLICT (kind,id) DO UPDATE SET body=EXCLUDED.body, revision=EXCLUDED.revision", kind, id, projectID, revision, body)
			batch.Queue("INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5) "+
				"ON CONFLICT (kind,id,revision) DO UPDATE SET body=EXCLUDED.body", kind, id, revision, projectID, body)
		case lpAt(write, "audit") != nil:
			audits = append(audits, lpAt(write, "audit"))
		case lpText(write, "removed") == "memberships":
			batch.Queue("DELETE FROM documents WHERE kind='memberships' AND id=$1", lpText(write, "id"))
		}
	}
	if err := pool.SendBatch(context.Background(), batch).Close(); err != nil {
		w.note("applying recorded writes: %v", err)
	}
	if len(audits) == 0 {
		return
	}
	err := w.store.Atomic(context.Background(), func(ctx context.Context) error {
		for _, audit := range audits {
			if err := w.store.Audit(ctx, lpText(audit, "projectId"), lpText(audit, "actorId"), lpText(audit, "action"),
				lpText(audit, "targetId"), int64(lpNumber(audit, "at"))); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		w.note("applying recorded audit entries: %v", err)
	}
}

// lpFailure is a recorded failure as a Go service or port fails: a domain error with its code, or another error.
func lpFailure(entry *jsjson.Object) error {
	code, ok := lpAt(entry, "failure").(string)
	if !ok {
		return nil
	}
	if code == "thrown" {
		return errors.New("the service failed")
	}
	return domain.NewError(domain.Code(code))
}

// lpDescribed is a call's arguments as testdata/typescript-control-loop.json.gz describes them: a user, project or
// pull request by its id and revision, a set as its sorted members, +Inf as "Infinity".
func lpDescribed(args ...any) []any {
	out := make([]any, len(args))
	ref := func(id string, revision float64) any { return jsjson.Obj("id", id, "revision", revision) }
	for i, arg := range args {
		switch v := arg.(type) {
		case *cstore.User:
			if v == nil {
				out[i] = nil
			} else {
				out[i] = ref(v.ID, v.Revision)
			}
		case *cstore.Project:
			out[i] = ref(v.ID, v.Revision)
		case *Pull:
			out[i] = ref(v.Value.ID, v.Value.Revision)
		case map[string]bool:
			var ids []string
			for id := range v {
				ids = append(ids, id)
			}
			sort.Strings(ids)
			members := make([]any, len(ids))
			for j, id := range ids {
				members[j] = id
			}
			out[i] = members
		case *string:
			if v == nil {
				out[i] = nil
			} else {
				out[i] = *v
			}
		case float64:
			if math.IsInf(v, 1) {
				out[i] = "Infinity"
			} else {
				out[i] = v
			}
		case int64:
			out[i] = float64(v)
		default:
			out[i] = v
		}
	}
	return out
}

// serve answers one service call as the TypeScript service answered the same call — same service, method and
// arguments, the first such call not yet answered — after writing what that call wrote, and logs the call.
func (w *loopWorld) serve(service, method string, args ...any) (any, *jsjson.Object, error) {
	described := lpCanonical(lpDescribed(args...))
	w.mu.Lock()
	w.calls = append(w.calls, service+"."+method+" "+described)
	var found *jsjson.Object
	for _, item := range w.services {
		if !item.used && lpText(item.entry, "service") == service && lpText(item.entry, "method") == method &&
			lpCanonical(lpAt(item.entry, "args")) == described {
			item.used, found = true, item.entry
			break
		}
	}
	w.mu.Unlock()
	if found == nil {
		w.note("%s.%s %s", service, method, described)
		return nil, nil, errors.New("a service call the TypeScript loop did not make")
	}
	if !lpBool(found, "beside") {
		w.apply(lpList(found, "writes"))
	}
	w.setClock(found)
	if err := lpFailure(found); err != nil {
		return nil, found, err
	}
	answer, _ := found.Get("answer")
	return answer, found, nil
}

func (w *loopWorld) pull(answer any, err error) (*Pull, error) {
	if err != nil || answer == nil {
		return nil, err
	}
	return parseRecord[cstore.PullsClass]("pulls", jsjson.MustStringify(answer))
}

func (w *loopWorld) raw(answer any, err error) (json.RawMessage, error) {
	if err != nil || answer == nil {
		return nil, err
	}
	return json.RawMessage(jsjson.MustStringify(answer)), nil
}

func (w *loopWorld) done(_ any, _ *jsjson.Object, err error) error { return err }

// verifyAs compares a read the loop decides by with the Go review automation's answer for the same records, when
// the TypeScript one wrote nothing and the Go one needs no provider read.
func verifyAs[T comparable](w *loopWorld, entry *jsjson.Object, name string, recorded T, real func() (T, error)) {
	if entry == nil || len(lpList(entry, "writes")) > 0 || lpAt(entry, "failure") != nil {
		return
	}
	got, err := real()
	if errors.Is(err, errProviderRead) {
		return
	}
	if err != nil || got != recorded {
		w.note("the Go automation's %s answered %v (%v), TypeScript %v", name, got, err, recorded)
	}
}

// verify is verifyAs of a yes-or-no read.
func (w *loopWorld) verify(entry *jsjson.Object, name string, recorded any, real func() (bool, error)) {
	verifyAs(w, entry, name, recorded == true, real)
}

type stubRuns struct{ w *loopWorld }

func (s stubRuns) Enqueue(_ context.Context, actor *cstore.User, projectID string, kind cstore.TaskKind, requestID *string,
	_ runshandler.EnqueueOptions) (json.RawMessage, error) {
	answer, _, err := s.w.serve("runs", "enqueue", actor, projectID, string(kind), requestID)
	return s.w.raw(answer, err)
}

type stubIntake struct{ w *loopWorld }

func (s stubIntake) PollScheduled(_ context.Context, id string, _ int64, _ ticketshandler.PollLanding) (int, error) {
	answer, _, err := s.w.serve("intake", "pollScheduled", id)
	count, _ := answer.(float64)
	return int(count), err
}

type stubDelivery struct{ w *loopWorld }

func (s stubDelivery) SettleBaseline(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("delivery", "settleBaseline", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubDelivery) SettleImprovement(_ context.Context, actor *cstore.User, projectID, runID string) (*Pull, error) {
	answer, _, err := s.w.serve("delivery", "settleImprovement", actor, projectID, runID)
	return s.w.pull(answer, err)
}

func (s stubDelivery) SettleRun(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("delivery", "settleRun", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubDelivery) SettleCommit(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("delivery", "settleCommit", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubDelivery) Refresh(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("delivery", "refresh", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubDelivery) Publishing(runID string) bool {
	answer, _, _ := s.w.serve("delivery", "publishing", runID)
	return answer == true
}

type stubAutomation struct{ w *loopWorld }

func (s stubAutomation) CancelQueued(_ context.Context, actor *cstore.User, projectID, id string) error {
	return s.w.done(s.w.serve("automation", "cancelQueued", actor, projectID, id))
}

func (s stubAutomation) StopQueued(_ context.Context, actor *cstore.User, projectID string, only map[string]bool) error {
	return s.w.done(s.w.serve("automation", "stopQueued", actor, projectID, only))
}

func (s stubAutomation) WithdrawAllDisallowed(_ context.Context, actor *cstore.User, projectID string) error {
	return s.w.done(s.w.serve("automation", "withdrawAllDisallowed", actor, projectID))
}

func (s stubAutomation) Reconciler(ctx context.Context, pull *Pull) (*cstore.User, error) {
	answer, entry, err := s.w.serve("automation", "reconciler", pull)
	recorded := lpText(answer, "id")
	verifyAs(s.w, entry, "reconciler", recorded, func() (string, error) {
		user, err := s.w.automation.Reconciler(ctx, pull)
		if user == nil {
			return "", err
		}
		return user.ID, err
	})
	if err != nil || answer == nil {
		return nil, err
	}
	user := lpDecoded[cstore.User](s.w.t, answer)
	return &user, nil
}

func (s stubAutomation) IsCurrent(ctx context.Context, pull *Pull) (bool, error) {
	answer, entry, err := s.w.serve("automation", "isCurrent", pull)
	s.w.verify(entry, "isCurrent", answer, func() (bool, error) { return s.w.automation.IsCurrent(ctx, pull) })
	return answer == true, err
}

func (s stubAutomation) Classify(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("automation", "classify", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubAutomation) ShowAdministered(_ context.Context, id string, missing bool) error {
	return s.w.done(s.w.serve("automation", "showAdministered", id, missing))
}

func (s stubAutomation) Merge(_ context.Context, actor *cstore.User, projectID, id string) (*Pull, error) {
	answer, _, err := s.w.serve("automation", "merge", actor, projectID, id)
	return s.w.pull(answer, err)
}

func (s stubAutomation) Voided(ctx context.Context, pull *Pull, project *cstore.Project) (bool, error) {
	answer, entry, err := s.w.serve("automation", "voided", pull, project)
	s.w.verify(entry, "voided", answer, func() (bool, error) { return s.w.automation.Voided(ctx, pull, project) })
	return answer == true, err
}

func (s stubAutomation) WithdrawVoided(_ context.Context, actor *cstore.User, projectID, id string) error {
	return s.w.done(s.w.serve("automation", "withdrawVoided", actor, projectID, id))
}

func (s stubAutomation) Unheld(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error) {
	answer, entry, err := s.w.serve("automation", "unheld", pull)
	s.w.verify(entry, "unheld", answer, func() (bool, error) { return s.w.automation.Unheld(ctx, pull, project, delivered) })
	return answer == true, err
}

func (s stubAutomation) Unruled(ctx context.Context, pull *Pull, project *cstore.Project, delivered *cstore.RunsClass) (bool, error) {
	answer, entry, err := s.w.serve("automation", "unruled", pull, project)
	s.w.verify(entry, "unruled", answer, func() (bool, error) { return s.w.automation.Unruled(ctx, pull, project, delivered) })
	return answer == true, err
}

type stubLanding struct{ w *loopWorld }

func (s stubLanding) Consider(_ context.Context, admin *cstore.User, project *cstore.Project, pull *Pull) error {
	return s.w.done(s.w.serve("landing", "consider", admin, project, pull))
}

type stubBaselines struct{ w *loopWorld }

func (s stubBaselines) AdoptOntology(_ context.Context, actor *cstore.User, projectID, id string, revision int64,
	mode profilehandler.OntologyAdoptionMode) (json.RawMessage, error) {
	answer, _, err := s.w.serve("baselines", "adoptOntology", actor, projectID, id, revision, string(mode))
	return s.w.raw(answer, err)
}

func (s stubBaselines) RenewAfterMerge(_ context.Context, actor *cstore.User, projectID, id string) (json.RawMessage, error) {
	answer, _, err := s.w.serve("baselines", "renewAfterMerge", actor, projectID, id)
	return s.w.raw(answer, err)
}

type stubEvolutions struct{ w *loopWorld }

func (s stubEvolutions) RequestReview(_ context.Context, actor *cstore.User, projectID, id string, revision float64) (json.RawMessage, error) {
	answer, _, err := s.w.serve("evolutions", "requestReview", actor, projectID, id, revision)
	return s.w.raw(answer, err)
}

type stubBenchmarks struct{ w *loopWorld }

func (s stubBenchmarks) Advance(_ context.Context, projectID *string) error {
	if projectID != nil {
		return s.w.done(s.w.serve("benchmarks", "advance", projectID))
	}
	return s.w.done(s.w.serve("benchmarks", "advance"))
}

type stubTelemetry struct{ w *loopWorld }

func (s stubTelemetry) Snapshot(context.Context) error {
	return s.w.done(s.w.serve("telemetry", "snapshot"))
}

type stubDefinitions struct{ w *loopWorld }

func (s stubDefinitions) ObserveAll(_ context.Context, until float64) error {
	return s.w.done(s.w.serve("factoryDefinitions", "observeAll", until))
}

type stubWriteBack struct{ w *loopWorld }

func (s stubWriteBack) ReconcileAll(_ context.Context, until float64) error {
	return s.w.done(s.w.serve("tickets", "reconcileAll", until))
}

type stubReconciliation struct{ w *loopWorld }

func (s stubReconciliation) ReconcileAll(context.Context) error {
	return s.w.done(s.w.serve("ticketReconciliation", "reconcileAll"))
}

type stubPeriods struct{ w *loopWorld }

func (s stubPeriods) Due(context.Context) error { return s.w.done(s.w.serve("patternPeriods", "due")) }

// port answers a port call the loop itself makes as the TypeScript port answered the same call, after writing
// what a test's port wrote while it answered.
func (w *loopWorld) port(port, operation string, matches func(input any) bool, into any) error {
	w.mu.Lock()
	var found *jsjson.Object
	for _, item := range w.ports {
		if !item.used && lpText(item.entry, "port") == port && lpText(item.entry, "operation") == operation &&
			matches(lpAt(item.entry, "input")) {
			item.used, found = true, item.entry
			break
		}
	}
	w.mu.Unlock()
	if found == nil {
		w.note("a %s call %s the TypeScript loop did not make", port, operation)
		return errors.New("an unexpected port call")
	}
	w.apply(lpList(found, "writes"))
	w.setClock(found)
	if err := lpFailure(found); err != nil {
		return err
	}
	return json.Unmarshal(jsjson.MustStringify(lpAt(found, "answer")), into)
}

// loopSource answers the probes the loop makes as the TypeScript provider answered them; the loop makes no other
// source call itself. The Go automation's checks (see verify) read no provider: with checks, every call fails
// with errProviderRead.
type loopSource struct {
	w      *loopWorld
	checks bool
}

var _ sourceport.Port = loopSource{}

// errProviderRead is the failure of a provider read a check of the Go automation made, which the recording
// cannot answer: the TypeScript service's own provider calls are not recorded.
var errProviderRead = errors.New("a provider read the recorded loop cannot answer")

func (s loopSource) unexpected(operation string) error {
	if s.checks {
		return errProviderRead
	}
	s.w.note("a source call %s the TypeScript loop did not make", operation)
	return errors.New("an unexpected source call")
}

func (s loopSource) Probe(context.Context, sourceport.Target, sourceport.Credential) (*sourceport.ProbeResult, error) {
	if s.checks {
		return nil, errProviderRead
	}
	var result *sourceport.ProbeResult
	return result, s.w.port("source", "probe", func(any) bool { return true }, &result)
}

func (s loopSource) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	return nil, s.unexpected("snapshot")
}

func (s loopSource) Pull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, s.unexpected("pull")
}

func (s loopSource) FindPull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, s.unexpected("findPull")
}

func (s loopSource) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	return nil, s.unexpected("branchPulls")
}

func (s loopSource) ReadBranch(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*string, error) {
	return nil, s.unexpected("readBranch")
}

func (s loopSource) ContainsCommit(context.Context, cstore.SourceConnection, sourceport.Credential, string, string) (*bool, error) {
	return nil, s.unexpected("containsCommit")
}

func (s loopSource) VerifyReviewer(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*sourceport.ReviewerCheck, error) {
	return nil, s.unexpected("verifyReviewer")
}

func (s loopSource) Publish(context.Context, cstore.SourceConnection, sourceport.Credential, sourceport.PublishInput, sourceport.Authorize) (*cstore.RemotePull, error) {
	return nil, s.unexpected("publish")
}

func (s loopSource) RerunChecks(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) ([]string, error) {
	return nil, s.unexpected("rerunChecks")
}

func (s loopSource) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	return nil, s.unexpected("ciFailures")
}

func (s loopSource) SetTierLabel(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *reviewtier.Tier, sourceport.Authorize) error {
	return s.unexpected("setTierLabel")
}

func (s loopSource) UpsertTierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *string, string, sourceport.Authorize) (string, error) {
	return "", s.unexpected("upsertTierComment")
}

func (s loopSource) ReviewState(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) (*sourceport.PullReviewState, error) {
	return nil, s.unexpected("reviewState")
}

func (s loopSource) RequestReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.ReviewRequest, sourceport.Authorize) error {
	return s.unexpected("requestReview")
}

func (s loopSource) WithdrawReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.unexpected("withdrawReview")
}

func (s loopSource) TierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull) (*sourceport.TierComment, error) {
	return nil, s.unexpected("tierComment")
}

func (s loopSource) Merge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return s.unexpected("merge")
}

func (s loopSource) CancelMerge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.Authorize) error {
	return s.unexpected("cancelMerge")
}

// loopRunner is a runner the loop makes no call on itself.
type loopRunner struct{ w *loopWorld }

var _ runtimeplatform.Runner = loopRunner{}

func (r loopRunner) unexpected(operation string) error {
	r.w.note("a runner call %s the TypeScript loop did not make", operation)
	return errors.New("an unexpected runner call")
}

func (r loopRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	return runtimeplatform.ToolReadiness{}, r.unexpected("readiness")
}

func (r loopRunner) Perform(context.Context, any, *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	return nil, r.unexpected("perform")
}

func (r loopRunner) Assess(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	return nil, r.unexpected("assess")
}

func (r loopRunner) Check(context.Context, *jsjson.Object, *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	return nil, r.unexpected("check")
}

func (r loopRunner) Recover(context.Context, map[string]bool, runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	return runtimeplatform.Recovery{}, r.unexpected("recover")
}

// loopDiscards is a runner that removes cached workspaces, answering as the TypeScript runner answered.
type loopDiscards struct{ loopRunner }

func (r loopDiscards) DiscardWorkspace(_ context.Context, owner runtimeplatform.WorkspaceOwner, _ any) (*rt.RuntimeDiscard, error) {
	var result rt.RuntimeDiscard
	want := lpCanonical(jsjson.Obj("projectId", owner.ProjectID, "requestId", owner.RequestID))
	err := r.w.port("runner", "discardWorkspace", func(input any) bool {
		items, _ := input.([]any)
		return len(items) > 0 && lpCanonical(items[0]) == want
	}, &result)
	if err != nil {
		return nil, err
	}
	return &result, nil
}

// lpCapabilities are a tracker's capabilities as the TypeScript connectors answer them.
type lpCapabilities struct {
	Creatable, Intake, Poll, Tickets, Reread bool
	WriteBack                                bool `json:"writeBack"`
	LabelProgress                            bool `json:"labelProgress"`
	TicketReviewSection                      bool `json:"ticketReviewSection"`
	TicketReviewLabel                        bool `json:"ticketReviewLabel"`
}

// loopTrackers answer the trackers' capabilities as the TypeScript connectors answered them to the loop; the
// loop makes no other tracker call itself.
type loopTrackers struct {
	w       *loopWorld
	answers map[string]events.Capabilities
	strict  bool
}

func (r loopTrackers) Capabilities(provider string) events.Capabilities {
	answer, ok := r.answers[provider]
	if !ok && r.strict {
		r.w.note("tracker capabilities of %s, which the TypeScript loop did not read", provider)
	}
	return answer
}

func (r loopTrackers) unexpected(call string) error {
	r.w.note("a tracker call %s", call)
	return errors.New("an unexpected tracker call")
}

func (r loopTrackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, r.unexpected("poll")
}

func (r loopTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, r.unexpected("fetchIssues")
}

func (r loopTrackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, r.unexpected("ticketAccess")
}

func (r loopTrackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, r.unexpected("ticketWrite")
}

func (r loopTrackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, r.unexpected("ticketReview")
}

// lpRules are the other features' rules over a context.
func lpRules(c *platform.Context, services *LoopServices) {
	services.TicketWaits = ticketshandler.Waits{Ctx: c}
	services.TicketReviews = ticketshandler.Reviews{Ctx: c}
	services.Approvals = projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c})
}

// newLoopWorld is the world of a recorded call; edits, when given, change the records it starts from first.
func newLoopWorld(t *testing.T, item *jsjson.Object, edits ...func(set map[string]map[string]string)) *loopWorld {
	t.Helper()
	w := &loopWorld{t: t, item: item, now: int64(lpNumber(item, "now"))}
	for _, entry := range lpList(item, "services") {
		w.services = append(w.services, &lpEntry{entry: entry.(*jsjson.Object)})
	}
	for _, entry := range lpList(item, "ports") {
		w.ports = append(w.ports, &lpEntry{entry: entry.(*jsjson.Object)})
	}
	for _, answer := range lpList(item, "controls") {
		w.controls = append(w.controls, answer.(string))
	}
	services := LoopServices{
		Runs: stubRuns{w}, Intake: stubIntake{w}, Delivery: stubDelivery{w}, Automation: stubAutomation{w},
		Landing: stubLanding{w}, Baselines: stubBaselines{w}, Evolutions: stubEvolutions{w}, Benchmarks: stubBenchmarks{w},
		Telemetry: stubTelemetry{w}, FactoryDefinitions: stubDefinitions{w}, Tickets: stubWriteBack{w},
		TicketReconciliation: stubReconciliation{w}, PatternPeriods: stubPeriods{w},
	}
	if lpAt(item, "before") != nil {
		w.db = apitest.NewDatabase(t)
		set := lpState(lpAt(item, "before"))
		for _, edit := range edits {
			edit(set)
		}
		lpSeed(t, w.db, set)
		w.store = w.db.Store()
		err := w.store.Atomic(t.Context(), func(ctx context.Context) error {
			for _, secret := range lpList(item, "secrets") {
				credential := lpDecoded[store.Credential](t, lpAt(secret, "credential"))
				if err := w.store.SaveSecret(ctx, lpText(secret, "projectId"), lpText(secret, "id"), credential); err != nil {
					return err
				}
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
		for _, value := range lpList(item, "sensitive") {
			w.store.RegisterSensitiveValue(value.(string))
		}
		answers := map[string]events.Capabilities{}
		if recorded, ok := lpAt(item, "capabilities").(*jsjson.Object); ok {
			for _, provider := range recorded.Keys() {
				value, _ := recorded.Get(provider)
				answers[provider] = events.Capabilities(lpDecoded[lpCapabilities](t, value))
			}
		}
		var runner runtimeplatform.Runner = loopRunner{w}
		if lpBool(item, "discards") {
			runner = loopDiscards{loopRunner{w}}
		}
		dependencies := platform.Dependencies{Store: w.store, Source: loopSource{w: w}, Runner: runner,
			Events: loopTrackers{w: w, answers: answers, strict: true}, DecisionBasis: requestshandler.RelevantDecisionBasis,
			Now: w.clock, ControlGuard: w.guard}
		if !lpBool(item, "discards") {
			// The TypeScript runner removed no workspaces: the Go context then has no runner to ask.
			dependencies.Runner = nil
		}
		if w.ctx, err = platform.NewContext(dependencies); err != nil {
			t.Fatal(err)
		}
		lpRules(w.ctx, &services)
		// The Go review automation over the same store, answering the reads it is asked for (see verify); it runs
		// under a context of its own, so its reads never take a lease check of the loop's.
		checks, err := platform.NewContext(platform.Dependencies{Store: w.store, Source: loopSource{w: w, checks: true},
			Events:        loopTrackers{w: w, answers: answers},
			DecisionBasis: requestshandler.RelevantDecisionBasis, Now: w.clock})
		if err != nil {
			t.Fatal(err)
		}
		waits := ticketshandler.Waits{Ctx: checks}
		delivery := deliveryhandler.NewDelivery(checks, projectshandler.NewApprovals(checks, requestshandler.DecisionScope{Ctx: checks}), waits)
		runs := runshandler.NewRuns(checks, projectshandler.NewApprovals(checks, requestshandler.DecisionScope{Ctx: checks}), reviewhandler.AcceptReview)
		w.automation = automation.New(checks, automation.DeliveryOf(delivery), runs, landing.NewLanding(checks, delivery, runs, waits), waits)
	}
	w.loop = NewLoop(w.ctx, services)
	state := lpAt(item, "state")
	w.loop.ticking, w.loop.remoting = lpBool(state, "ticking"), lpBool(state, "remoting")
	w.loop.observing, w.loop.writing = lpBool(state, "observingFactories"), lpBool(state, "writingTickets")
	// Work an earlier call started beside the loop that ended while this call ran lets this call start it again:
	// the TypeScript loop then started it.
	for _, entry := range lpList(item, "services") {
		switch lpText(entry, "service") {
		case "factoryDefinitions":
			w.loop.observing = false
		case "tickets":
			w.loop.writing = false
		}
	}
	w.loop.lastRemote = int64(lpNumber(state, "lastRemote"))
	return w
}

// lpDue is a recorded due set: nil for none given.
func lpDue(value any) Due {
	items, ok := value.([]any)
	if !ok {
		return nil
	}
	due := Due{}
	for _, id := range items {
		due[id.(string)] = true
	}
	return due
}

// call makes the recorded call on the Go loop and waits for the work it started beside itself.
func (w *loopWorld) call() error {
	args := lpAt(w.item, "args")
	options := lpAt(args, "options")
	ctx := context.Background()
	var err error
	switch lpText(w.item, "call") {
	case "pass":
		err = w.loop.Pass(ctx, lpDue(lpAt(args, "due")), PassOptions{
			SkipTickets: lpAt(options, "tickets") == false, SkipPolls: lpAt(options, "polls") == false,
			SkipRemote: lpAt(options, "remote") == false, SkipBeside: lpAt(options, "beside") == false,
		})
	case "remote":
		err = w.loop.Remote(ctx, lpDue(lpAt(args, "due")), RemoteOptions{Cleanup: lpBool(options, "cleanup"), Heads: lpBool(options, "heads")})
	case "beside":
		until := math.Inf(1)
		if value, ok := lpAt(args, "until").(float64); ok {
			until = value
		}
		w.loop.Beside(ctx, until)
	default:
		w.t.Fatalf("no Go entry point for %s", lpText(w.item, "call"))
	}
	w.loop.Settled()
	return err
}

// lpBesideServices are the services whose work the loop starts beside itself, side by side.
var lpBesideServices = map[string]bool{"factoryDefinitions": true, "tickets": true, "telemetry": true}

// lpOrdered is a call log with the calls the loop makes side by side — polls of connections, and the work it
// starts beside itself — in sorted order within each run of them, since their order is their scheduler's.
func lpOrdered(calls []string) []string {
	out := slices.Clone(calls)
	group := func(call string) string {
		service := strings.SplitN(call, ".", 2)[0]
		switch {
		case strings.HasPrefix(call, "intake.pollScheduled "):
			return "poll"
		case lpBesideServices[service]:
			return "beside"
		}
		return ""
	}
	for start := 0; start < len(out); {
		end := start + 1
		if kind := group(out[start]); kind != "" {
			for end < len(out) && group(out[end]) == kind {
				end++
			}
			slices.Sort(out[start:end])
		}
		start = end
	}
	return out
}

// tsAfter is every record the TypeScript call left: those it started from with every write of the loop itself,
// of the service calls it made (not their work beside the loop) and of the ports it used, in commit order, and the
// audit entries of those writes by project.
func (w *loopWorld) tsAfter() (map[string]map[string]string, map[string][]string) {
	records := lpState(lpAt(w.item, "before"))
	var writes []any
	writes = append(writes, lpList(w.item, "own")...)
	for _, entry := range lpList(w.item, "services") {
		if !lpBool(entry, "beside") {
			writes = append(writes, lpList(entry, "writes")...)
		}
	}
	for _, entry := range lpList(w.item, "ports") {
		writes = append(writes, lpList(entry, "writes")...)
	}
	slices.SortStableFunc(writes, func(a, b any) int { return compare(lpNumber(a, "seq"), lpNumber(b, "seq")) })
	audits := map[string][]string{}
	for _, write := range writes {
		switch {
		case lpAt(write, "record") != nil:
			body := lpRecord(lpAt(write, "record"))
			value, _ := jsjson.Parse(body)
			kind := lpText(write, "kind")
			if records[kind] == nil {
				records[kind] = map[string]string{}
			}
			records[kind][lpText(value, "id")] = body
		case lpAt(write, "audit") != nil:
			audit := lpAt(write, "audit")
			project := lpText(audit, "projectId")
			audits[project] = append(audits[project], lpJSON(jsjson.Obj("actorId", lpAt(audit, "actorId"),
				"action", lpAt(audit, "action"), "targetId", lpAt(audit, "targetId"), "at", lpAt(audit, "at"))))
		case lpText(write, "removed") == "memberships":
			delete(records["memberships"], lpText(write, "id"))
		}
	}
	return records, audits
}

// goAfter is every record of the Go store and its audit entries by project.
func (w *loopWorld) goAfter(projects []string) (map[string]map[string]string, map[string][]string) {
	records := map[string]map[string]string{}
	for _, kind := range lpKinds {
		raws, err := w.store.List(context.Background(), store.Kind(kind), nil)
		if err != nil {
			w.t.Fatal(err)
		}
		for _, raw := range raws {
			value, _ := jsjson.ParseBytes(raw)
			if records[kind] == nil {
				records[kind] = map[string]string{}
			}
			records[kind][lpText(value, "id")] = string(raw)
		}
	}
	for id := range records["projects"] {
		if !slices.Contains(projects, id) {
			projects = append(projects, id)
		}
	}
	audits := map[string][]string{}
	for _, project := range projects {
		entries, err := w.store.History(context.Background(), project, 0, store.PageSize)
		if err != nil {
			w.t.Fatal(err)
		}
		for _, entry := range entries {
			audits[project] = append(audits[project], lpJSON(jsjson.Obj("actorId", entry.ActorID, "action", entry.Action,
				"targetId", entry.TargetID, "at", float64(entry.At))))
		}
	}
	return records, audits
}

// Every call the TypeScript tests made on the control loop — the periodic pass with each part a caller leaves out,
// the reconciliation of pull requests and remote receipts with its duties alone or for due projects and heads, and
// the work started beside it — is made again on the Go loop from the same loop state, records, clock and answers of
// the services, ports and lease checks: it makes the same calls on the services in the same order (the calls made
// side by side in any order), with the same arguments, makes the same port calls and lease checks, fails the same
// way, leaves the same records byte for byte and records the same audit entries. The reads the loop decides a pull
// request's processing by (whose authority reconciles it, and whether its tier is voided, unheld, unruled or
// current) are answered by the Go review automation as well, where they read no provider, and must be the
// TypeScript service's answers. The test files are every file of tests/, as
// testdata/typescript-control-loop.json.gz records them.
func TestControlLoopAsTypeScript(t *testing.T) {
	cases := lpList(lpFixture(), "cases")
	if len(cases) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, value := range cases {
		item := value.(*jsjson.Object)
		t.Run(fmt.Sprintf("%s#%d %s", lpText(item, "test"), i, lpText(item, "call")), func(t *testing.T) {
			t.Parallel()
			lpReplay(t, item)
		})
	}
}

// lpWithinPollFloor is a recorded call as the raised polling floor changes it: the interval's lower bound and
// default rose to 60 seconds after the TypeScript runs were recorded (docs/adr/projects/profile/0001-profile.md),
// so a scheduled poll the TypeScript loop made of a connection it had polled less than 60 seconds before is not
// made now, and neither are its writes. Every recorded interval of 60 seconds or more polled as it does now.
func lpWithinPollFloor(item *jsjson.Object) *jsjson.Object {
	before := lpAt(item, "before")
	if before == nil {
		return item
	}
	connections := lpState(before)["eventConnections"]
	var kept []any
	dropped := false
	for _, entry := range lpList(item, "services") {
		if lpText(entry, "service") == "intake" && lpText(entry, "method") == "pollScheduled" {
			id, _ := lpList(entry, "args")[0].(string)
			if body, ok := connections[id]; ok {
				connection, _ := jsjson.Parse(body)
				now := lpNumber(item, "now")
				if at, ok := lpAt(entry, "now").(float64); ok {
					now = at
				}
				if last, ok := lpAt(connection, "lastPolledAt").(float64); ok && now-last < float64(factory.FactoryPollMS.Min) {
					dropped = true
					continue
				}
			}
		}
		kept = append(kept, entry)
	}
	if !dropped {
		return item
	}
	if kept == nil {
		kept = []any{}
	}
	return item.Clone().Set("services", kept)
}

func lpReplay(t *testing.T, item *jsjson.Object) {
	// A TypeScript test may store a record the canonical-record contract refuses (a partial fixture value); the Go
	// store's readers refuse it, so such a call says nothing of the loop.
	if before := lpAt(item, "before"); before != nil {
		for kind, bodies := range lpState(before) {
			for _, body := range bodies {
				if err := cstore.Validate(kind, []byte(body)); err != nil {
					t.Skipf("the TypeScript test stored a %s record outside the contract: %v", kind, err)
				}
			}
		}
	}
	item = lpWithinPollFloor(item)
	w := newLoopWorld(t, item)
	err := w.call()
	for _, missed := range w.missed {
		t.Errorf("not as TypeScript: %s", missed)
	}
	var want []string
	for _, entry := range lpList(item, "services") {
		want = append(want, lpText(entry, "service")+"."+lpText(entry, "method")+" "+lpCanonical(lpAt(entry, "args")))
	}
	if got, want := lpOrdered(w.calls), lpOrdered(want); !slices.Equal(got, want) {
		t.Errorf("service calls\n%s\nwant\n%s", strings.Join(got, "\n"), strings.Join(want, "\n"))
	}
	for _, entry := range w.ports {
		if !entry.used {
			t.Errorf("a port call the Go loop did not make: %s %s", lpText(entry.entry, "port"), lpText(entry.entry, "operation"))
		}
	}
	if w.checked != len(w.controls) {
		t.Errorf("lease checks %d, TypeScript %d", w.checked, len(w.controls))
	}
	var code any
	if err != nil {
		code = "thrown"
		var public *domain.Error
		if errors.As(err, &public) {
			code = string(public.Code)
		}
	}
	if want := lpAt(item, "failure"); lpJSON(code) != lpJSON(want) {
		t.Errorf("failure %v (%v), want %v", code, err, want)
	}
	if w.store == nil {
		return
	}
	tsRecords, tsAudits := w.tsAfter()
	var projects []string
	for project := range tsAudits {
		projects = append(projects, project)
	}
	goRecords, goAudits := w.goAfter(projects)
	for _, kind := range lpKinds {
		for id, body := range tsRecords[kind] {
			got, ok := goRecords[kind][id]
			if !ok {
				t.Errorf("%s %s: left by TypeScript, not by Go", kind, id)
			} else if got != body {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got, body)
			}
		}
		for id, body := range goRecords[kind] {
			if _, ok := tsRecords[kind][id]; !ok {
				t.Errorf("%s %s: left by Go, not by TypeScript:\n%s", kind, id, body)
			}
		}
	}
	for project := range goAudits {
		if !slices.Contains(projects, project) {
			projects = append(projects, project)
		}
	}
	for _, project := range projects {
		if got, want := goAudits[project], tsAudits[project]; !slices.Equal(got, want) {
			t.Errorf("audits of %s\n%s\nwant\n%s", project, strings.Join(got, "\n"), strings.Join(want, "\n"))
		}
	}
}
