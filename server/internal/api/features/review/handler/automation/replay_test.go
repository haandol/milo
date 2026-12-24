package automation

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
	"sync/atomic"
	"testing"
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/api/apitest"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/handler/landing"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	reviewdomain "github.com/haandol/milo/server/internal/api/features/review/domain"
	reviewhandler "github.com/haandol/milo/server/internal/api/features/review/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5"
)

// rpFixture is what the TypeScript tests' calls on the review automation service recorded: each call with the
// records it started from and ended with, the provider's and the runner's answers (with the runner's lifecycle
// calls), the composed hooks' calls, and what it answered and audited: the recorded TypeScript behavior,
// testdata/typescript-automation.json.gz.
var rpFixture = sync.OnceValue(func() *jsjson.Object {
	file, err := os.Open("testdata/typescript-automation.json.gz")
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

// rpKinds are the kinds a recorded call reads or writes, in testdata/typescript-automation.json.gz.
var rpKinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "examples", "policies", "operations", "controlJobs", "evolutions",
	"ticketStatuses", "ticketReviews", "eventConnections"}

func rpAt(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

func rpList(value any, path ...string) []any {
	items, _ := rpAt(value, path...).([]any)
	return items
}

func rpText(value any, path ...string) string {
	s, _ := rpAt(value, path...).(string)
	return s
}

func rpJSON(value any) string { return string(jsjson.MustStringify(value)) }

// rpCanonical is a JSON value's text with every object's keys sorted, so two values are the same whatever order
// their keys were written in; undefined members are left out.
func rpCanonical(value any) string {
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

// rpParsed is a Go value's JSON as a jsjson value.
func rpParsed(value any) any {
	raw, err := json.Marshal(value)
	if err != nil {
		panic(err)
	}
	out, err := jsjson.ParseBytes(raw)
	if err != nil {
		panic(err)
	}
	return out
}

// rpMetadataRound is a recorded round as the runtime records it now: each message part's length in place of
// its text, argument or answer, and a call without messages marked so. The recorded TypeScript rounds held
// message content, which model-call records no longer carry (platform/observability ADR, 2026-12-08).
func rpMetadataRound(value any) any {
	round, err := jsjson.Parse(string(jsjson.MustStringify(value)))
	if err != nil {
		panic(err)
	}
	calls, _ := rpAt(round, "calls").([]any)
	for _, call := range calls {
		record := call.(*jsjson.Object)
		if omitted, ok := record.Get("contentOmitted"); ok {
			record.Delete("contentOmitted")
			record.Set("messagesOmitted", omitted)
		}
		for _, side := range []string{"input", "output"} {
			messages, _ := rpAt(record, side).([]any)
			for _, message := range messages {
				parts, _ := rpAt(message, "parts").([]any)
				for _, part := range parts {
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

func rpDecoded[T any](t *testing.T, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// rpState is a recorded record set by kind, each record as its JSON text.
func rpState(index any) map[string][]string {
	f := rpFixture()
	records := rpList(f, "records")
	set := map[string][]string{}
	object := rpList(f, "states")[int(index.(float64))].(*jsjson.Object)
	for _, kind := range object.Keys() {
		for _, item := range rpList(object, kind) {
			set[kind] = append(set[kind], records[int(item.(float64))].(string))
		}
	}
	return set
}

// rpRecorded is what the replay reads of a recorded record's text: its id, project and revision, whether it is an
// object at all, and whether it is valid UTF-8 (read as bytes, it then parses the same).
type rpRecorded struct {
	id, projectID string
	revision      float64
	object, valid bool
}

var (
	// rpRecords are the record texts read so far, each parsed once per test process.
	rpRecords sync.Map // text → rpRecorded
	// rpNormalizedRecords are the recorded records' texts normalized so far, by kind and text.
	rpNormalizedRecords sync.Map // [2]string{kind, text} → string
)

// rpRecordOf is the id, project and revision of a record's text; a text is parsed once per test process, and
// what it answers are values no caller can change for another.
func rpRecordOf(body string) (rpRecorded, error) {
	if known, ok := rpRecords.Load(body); ok {
		return known.(rpRecorded), nil
	}
	value, err := jsjson.Parse(body)
	if err != nil {
		return rpRecorded{}, err
	}
	object, isObject := value.(*jsjson.Object)
	record := rpRecorded{id: rpText(value, "id"), object: isObject, valid: utf8.ValidString(body)}
	if isObject {
		record.projectID, _ = object.String("projectId")
		record.revision, _ = object.Number("revision")
	}
	rpRecords.Store(body, record)
	return record, nil
}

// rpRecordedNormalized is rpNormalized of a recorded record's text, worked out once per kind and text.
func rpRecordedNormalized(kind, body string) string {
	key := [2]string{kind, body}
	if known, ok := rpNormalizedRecords.Load(key); ok {
		return known.(string)
	}
	normalized := rpNormalized(kind, body)
	rpNormalizedRecords.Store(key, normalized)
	return normalized
}

// rpSeed writes every record of a set at its recorded revision, as its current revision.
func rpSeed(t *testing.T, db *apitest.Database, set map[string][]string) {
	t.Helper()
	pool := db.Pool(1)
	defer pool.Close()
	batch := &pgx.Batch{}
	for kind, texts := range set {
		for _, body := range texts {
			record, err := rpRecordOf(body)
			if err != nil {
				t.Fatal(err)
			}
			if !record.object {
				t.Fatalf("a recorded %s record is no object: %s", kind, body)
			}
			id, projectID, revision := record.id, record.projectID, record.revision
			batch.Queue("INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5)", kind, id, projectID, int64(revision), body)
			batch.Queue("INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5)", kind, id, int64(revision), projectID, body)
		}
	}
	if err := pool.SendBatch(t.Context(), batch).Close(); err != nil {
		t.Fatal(err)
	}
}

// replayEntry is one recorded port answer.
type replayEntry struct {
	entry *jsjson.Object
	used  bool
}

// replayHook is one call of a composed hook, as the recording describes it.
type replayHook struct {
	hook string
	args *jsjson.Object
}

// replayWorld is what one replayed call runs on: a store of the test's own holding the records the recorded call
// started from and the project credentials, a context over it whose clock stands at the call's time and moves to
// each recorded answer's, the recorded provider, runner and trackers, the Go delivery and runs services, landing
// and the automation service, wired as the service wiring composes them.
type replayWorld struct {
	t          *testing.T
	db         *apitest.Database
	store      *store.Store
	ctx        *platform.Context
	delivery   *deliveryhandler.Delivery
	runs       *runshandler.Runs
	automation *Automation

	mu     sync.Mutex
	now    int64
	source []*replayEntry
	runner []*replayEntry
	missed []string
	hooks  []replayHook

	// beforeAnswer, when set, runs before a recorded port answer is given: a change a test injects while the port
	// answers, such as a concurrent call's writes.
	beforeAnswer func(ctx context.Context, operation string, entry *jsjson.Object)
	// extra, when set, answers a source call no recorded entry answers (handled false leaves it unexpected): the
	// provider a test scripts for calls an injected change leads to.
	extra func(ctx context.Context, operation string, input []any, authorize sourceport.Authorize) (answer any, handled bool, err error)
}

func (w *replayWorld) note(format string, args ...any) {
	w.mu.Lock()
	w.missed = append(w.missed, fmt.Sprintf(format, args...))
	w.mu.Unlock()
}

func (w *replayWorld) clock() int64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.now
}

// setClock moves the clock to the time a recorded answer arrived; answers of concurrent calls arrive in any
// order, so the clock never moves back.
func (w *replayWorld) setClock(entry *jsjson.Object) {
	if now, ok := rpAt(entry, "now").(float64); ok {
		w.mu.Lock()
		w.now = max(w.now, int64(now))
		w.mu.Unlock()
	}
}

func (w *replayWorld) record(hook string, args *jsjson.Object) {
	w.mu.Lock()
	w.hooks = append(w.hooks, replayHook{hook: hook, args: args})
	w.mu.Unlock()
}

// find is the first unused recorded entry of the operation whose input reads as input (keys in any order),
// marked used; nil when there is none.
func (w *replayWorld) find(entries []*replayEntry, operation string, input any) *jsjson.Object {
	w.mu.Lock()
	defer w.mu.Unlock()
	key := rpCanonical(input)
	for _, item := range entries {
		if !item.used && rpText(item.entry, "operation") == operation && rpCanonical(rpAt(item.entry, "input")) == key {
			item.used = true
			return item.entry
		}
	}
	return nil
}

// take is find, noting a call no recorded entry answers.
func (w *replayWorld) take(entries []*replayEntry, operation string, input any) *jsjson.Object {
	if entry := w.find(entries, operation, input); entry != nil {
		return entry
	}
	w.mu.Lock()
	defer w.mu.Unlock()
	key := rpCanonical(input)
	var recorded []string
	for _, item := range entries {
		if rpText(item.entry, "operation") == operation {
			recorded = append(recorded, fmt.Sprintf("used=%v %s", item.used, rpCanonical(rpAt(item.entry, "input"))))
		}
	}
	w.missed = append(w.missed, fmt.Sprintf("%s %s; recorded: %s", operation, key, strings.Join(recorded, " | ")))
	return nil
}

func newReplayWorld(t *testing.T, item *jsjson.Object) *replayWorld {
	t.Helper()
	db := apitest.NewDatabase(t)
	rpSeed(t, db, rpState(rpAt(item, "before")))
	s := db.Store()
	secrets := rpAt(rpFixture(), "secrets").(*jsjson.Object)
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, body := range rpState(rpAt(item, "before"))["projects"] {
			project, _ := jsjson.Parse(body)
			id := rpText(project, "connection", "credentialId")
			secret, ok := rpAt(secrets, id).(*jsjson.Object)
			if !ok || rpText(secret, "projectId") != rpText(project, "id") {
				continue
			}
			var credential store.Credential
			if err := json.Unmarshal(jsjson.MustStringify(rpAt(secret, "credential")), &credential); err != nil {
				return err
			}
			if err := s.SaveSecret(ctx, rpText(secret, "projectId"), id, credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	w := &replayWorld{t: t, db: db, store: s}
	now, _ := item.Number("now")
	w.now = int64(now)
	for _, entry := range rpList(item, "source") {
		w.source = append(w.source, &replayEntry{entry: entry.(*jsjson.Object)})
	}
	for _, entry := range rpList(item, "runner") {
		w.runner = append(w.runner, &replayEntry{entry: entry.(*jsjson.Object)})
	}
	trackers := replayTrackers{w: w, answers: map[string]events.Capabilities{}}
	if recorded, ok := rpAt(item, "capabilities").(*jsjson.Object); ok {
		for _, provider := range recorded.Keys() {
			value, _ := recorded.Get(provider)
			trackers.answers[provider] = rpDecoded[replayCapabilities](t, value).capabilities()
		}
	}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Source: &replaySource{w}, Runner: &replayRunner{w}, Events: trackers,
		DecisionBasis: requestshandler.RelevantDecisionBasis, Now: w.clock})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = c
	tickets := ticketshandler.Waits{Ctx: c}
	w.delivery = deliveryhandler.NewDelivery(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), tickets)
	w.runs = runshandler.NewRuns(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), reviewhandler.AcceptReview)
	landings := landing.NewLanding(c, w.delivery, w.runs, tickets)
	w.automation = New(c, DeliveryOf(w.delivery), w.runs, landings, tickets)
	// The TypeScript service judged before a pull request's judgment fixed the project's verification strength.
	// The recorded profiles declare no check kind, so the strength changes no tier, provider call or merge
	// (TestAJudgmentFixesTheVerificationStrengthAndChangesNoTier); the tier judgement's own tests cover what it
	// records, shows and enforces.
	w.automation.unfixedStrength = true
	w.delivery.ReleaseTierLabel = w.automation.ReleaseTierLabel
	w.delivery.OnMerged = func(_ context.Context, pull *Pull, first bool) error {
		w.record("onMerged", jsjson.Obj("pull", pull.Value.ID, "first", first))
		return nil
	}
	w.delivery.OnEnded = func(run *Run) { w.record("onEnded", jsjson.Obj("run", run.Value.ID)) }
	w.runs.OnEnded = func(run *cstore.RunsClass, _ *float64, _ float64, _, _ bool) {
		w.record("runs.onEnded", jsjson.Obj("run", run.ID))
	}
	// A record a TypeScript test's replacement failed before it reached the service's own fails here too, once
	// each and in order, for the record whose changes are the same.
	faults := rpList(item, "faults")
	w.automation.recordFault = func(_ context.Context, changes *jsjson.Object) error {
		w.mu.Lock()
		defer w.mu.Unlock()
		if len(faults) == 0 || rpCanonical(changes) != rpCanonical(rpAt(faults[0], "changes")) {
			return nil
		}
		code := rpText(faults[0], "failure")
		faults = faults[1:]
		return domain.NewError(domain.Code(code))
	}
	w.automation.OnValidationRound = func(_ context.Context, policy PolicyRef, exampleIDs []string, round runtimeplatform.ModelCallRound) error {
		w.record("onValidationRound", jsjson.Obj("policy", jsjson.Obj("id", policy.ID, "projectId", policy.ProjectID, "revision", policy.Revision),
			"exampleIds", deliveryrecords.StringValues(exampleIDs), "round", rpRound(round)))
		return nil
	}
	return w
}

// rpRound is a validation round as the TypeScript service hands it to its hook.
func rpRound(round runtimeplatform.ModelCallRound) *jsjson.Object {
	calls := rpParsed(round.Calls)
	if round.Calls == nil {
		calls = []any{}
	}
	return jsjson.Obj("workId", round.WorkID, "model", nullText(round.Model), "calls", calls, "interrupted", round.Interrupted)
}

// replayCapabilities are a tracker's capabilities as the TypeScript connectors answer them.
type replayCapabilities struct {
	Creatable, Intake, Poll, Tickets, Reread bool
	WriteBack                                bool `json:"writeBack"`
	LabelProgress                            bool `json:"labelProgress"`
	TicketReviewSection                      bool `json:"ticketReviewSection"`
	TicketReviewLabel                        bool `json:"ticketReviewLabel"`
}

func (f replayCapabilities) capabilities() events.Capabilities {
	return events.Capabilities{Creatable: f.Creatable, Intake: f.Intake, Poll: f.Poll, Tickets: f.Tickets,
		Reread: f.Reread, WriteBack: f.WriteBack, LabelProgress: f.LabelProgress, TicketReviewSection: f.TicketReviewSection,
		TicketReviewLabel: f.TicketReviewLabel}
}

// replayTrackers answer the trackers' capabilities as the TypeScript connectors answered them during the
// recorded call; a recorded call makes no other tracker call.
type replayTrackers struct {
	w       *replayWorld
	answers map[string]events.Capabilities
}

func (r replayTrackers) Capabilities(provider string) events.Capabilities {
	answer, ok := r.answers[provider]
	if !ok {
		r.w.note("tracker capabilities of %s, which the TypeScript service did not read", provider)
		return events.NoCapabilities
	}
	return answer
}

func (r replayTrackers) unexpected(call string) error {
	r.w.note("a tracker call %s", call)
	return errors.New("an unexpected tracker call")
}

func (r replayTrackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, r.unexpected("poll")
}

func (r replayTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, r.unexpected("fetchIssues")
}

func (r replayTrackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, r.unexpected("ticketAccess")
}

func (r replayTrackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, r.unexpected("ticketWrite")
}

func (r replayTrackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, r.unexpected("ticketReview")
}

// apply writes the records of a recorded state the store holds at an earlier revision, and those of the kinds
// the services never create that it lacks (every one it lacks when the answer ran work of the test's, injected,
// such as a merge a test made while its port answered), and removes the memberships the state no longer has:
// what a test's port changed while it answered, such as a revoked role or a changed reviewer.
func (w *replayWorld) apply(index any, injected bool) {
	set := rpState(index)
	current := w.records()
	pool := w.db.Pool(1)
	defer pool.Close()
	batch := &pgx.Batch{}
	for kind, texts := range set {
		for _, body := range texts {
			value, _ := jsjson.Parse(body)
			object := value.(*jsjson.Object)
			id, _ := object.String("id")
			projectID, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			if held, ok := current[kind][id]; ok {
				stored, _ := jsjson.Parse(held)
				if have, _ := stored.(*jsjson.Object).Number("revision"); have >= revision {
					continue
				}
			} else if !injected && slices.Contains([]string{"pulls", "operations", "runs", "examples", "policies"}, kind) {
				continue
			}
			batch.Queue("INSERT INTO documents(kind,id,project_id,revision,body) VALUES($1,$2,$3,$4,$5) "+
				"ON CONFLICT (kind,id) DO UPDATE SET body=EXCLUDED.body, revision=EXCLUDED.revision", kind, id, projectID, int64(revision), body)
			batch.Queue("INSERT INTO revisions(kind,id,revision,project_id,body) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
				kind, id, int64(revision), projectID, body)
		}
	}
	kept := map[string]bool{}
	for _, body := range set["memberships"] {
		value, _ := jsjson.Parse(body)
		kept[rpText(value, "id")] = true
	}
	for id := range current["memberships"] {
		if !kept[id] {
			batch.Queue("DELETE FROM documents WHERE kind='memberships' AND id=$1", id)
		}
	}
	if err := pool.SendBatch(context.Background(), batch).Close(); err != nil {
		w.note("applying a recorded state: %v", err)
	}
}

// records are the store's records by kind and id, each as its JSON text.
func (w *replayWorld) records() map[string]map[string]string {
	all := map[string]map[string]string{}
	for _, kind := range rpKinds {
		raws, err := w.store.List(context.Background(), store.Kind(kind), nil)
		if err != nil {
			w.note("listing %s: %v", kind, err)
			continue
		}
		for _, raw := range raws {
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			if known, ok := rpRecords.Load(string(raw)); ok && known.(rpRecorded).valid {
				all[kind][known.(rpRecorded).id] = string(raw)
				continue
			}
			value, _ := jsjson.ParseBytes(raw)
			all[kind][rpText(value, "id")] = string(raw)
		}
	}
	return all
}

// rpFailure is a recorded failure as the Go port fails: its code and the kind of failure
// testdata/typescript-automation.json.gz names.
func rpFailure(entry *jsjson.Object) error {
	code, ok := rpAt(entry, "failure").(string)
	if !ok {
		return nil
	}
	switch rpText(entry, "kind") {
	case "detached":
		return runtimeplatform.ErrWorkDetached
	case "infrastructure":
		return &runtimeplatform.InfrastructureFailure{Code: domain.Code(code)}
	case "commitLimit":
		return &sourceport.CommitLimitExceeded{}
	}
	if rpAt(entry, "limit") == true {
		return &sourceport.CommitLimitExceeded{}
	}
	if code == "thrown" {
		return errors.New("the port failed")
	}
	return domain.NewError(domain.Code(code))
}

// answered is what a port answers for a recorded entry: it changes the records as the TypeScript test's port did,
// moves the clock, and answers the recorded failure or decodes the recorded answer.
func (w *replayWorld) answered(entry *jsjson.Object, into any) error {
	if index, ok := rpAt(entry, "afterAnswer").(float64); ok {
		w.apply(index, rpAt(entry, "injected") == true)
	}
	w.setClock(entry)
	if err := rpFailure(entry); err != nil {
		return err
	}
	if into == nil {
		return nil
	}
	return json.Unmarshal(jsjson.MustStringify(rpAt(entry, "answer")), into)
}

// replaySource answers each source call as the TypeScript provider answered the same call: same operation and
// arguments (keys in any order), the first such call not yet answered. A call the TypeScript service did not make
// fails.
type replaySource struct{ w *replayWorld }

var _ sourceport.Port = (*replaySource)(nil)

func (s *replaySource) answer(ctx context.Context, operation string, input []any, authorize sourceport.Authorize, into any) error {
	w := s.w
	entry := w.find(w.source, operation, input)
	if entry == nil && w.extra != nil {
		answer, handled, err := w.extra(ctx, operation, input, authorize)
		if handled {
			if err != nil || into == nil {
				return err
			}
			return json.Unmarshal(jsjson.MustStringify(answer), into)
		}
	}
	if entry == nil {
		entry = w.take(w.source, operation, input)
	}
	if entry == nil {
		return errors.New("a source call the TypeScript service did not make")
	}
	if w.beforeAnswer != nil {
		w.beforeAnswer(ctx, operation, entry)
	}
	if index, ok := rpAt(entry, "beforeAuthorize").(float64); ok {
		w.apply(index, rpAt(entry, "injected") == true)
	}
	if authorized, ok := rpAt(entry, "authorized").(string); ok && authorize != nil {
		err := authorize(ctx)
		if (authorized == "ok") != (err == nil) {
			w.note("%s authorize answered %v, TypeScript %s", operation, err, authorized)
		}
		if err != nil {
			w.setClock(entry)
			return err
		}
	}
	return w.answered(entry, into)
}

func rpRemote(pull *cstore.RemotePull) any { return rpParsed(pull) }

func (s *replaySource) Probe(ctx context.Context, _ sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	var result *sourceport.ProbeResult
	return result, s.answer(ctx, "probe", []any{}, nil, &result)
}

func (s *replaySource) Snapshot(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	var result *rt.RuntimeSnapshot
	return result, s.answer(ctx, "snapshot", []any{sha}, nil, &result)
}

func (s *replaySource) Pull(ctx context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "pull", []any{remoteID}, nil, &result)
}

func (s *replaySource) FindPull(ctx context.Context, _ sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "findPull", []any{branch}, nil, &result)
}

func (s *replaySource) BranchPulls(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	var result []sourceport.BranchPull
	return result, s.answer(ctx, "branchPulls", []any{branch}, nil, &result)
}

func (s *replaySource) ReadBranch(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	var result *string
	return result, s.answer(ctx, "readBranch", []any{branch}, nil, &result)
}

func (s *replaySource) ContainsCommit(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	var result *bool
	return result, s.answer(ctx, "containsCommit", []any{version, commit}, nil, &result)
}

func (s *replaySource) VerifyReviewer(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	var result *sourceport.ReviewerCheck
	return result, s.answer(ctx, "verifyReviewer", []any{identity}, nil, &result)
}

// rpPublishInput is a publication as the TypeScript service hands it to the provider.
func rpPublishInput(input sourceport.PublishInput) *jsjson.Object {
	object := jsjson.Obj("taskId", input.TaskID, "branch", input.Branch, "baseSha", input.BaseSHA,
		"expectedHead", nullText(input.ExpectedHead))
	if input.ExpectedPull != nil {
		object.Set("expectedPull", *input.ExpectedPull)
	}
	changes := make([]any, len(input.Changes))
	for i, change := range input.Changes {
		changes[i] = rpParsed(change)
	}
	return object.Set("changes", changes).Set("title", input.Title).Set("body", input.Body).Set("draft", input.Draft)
}

func (s *replaySource) Publish(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "publish", []any{rpPublishInput(input)}, authorize, &result)
}

func (s *replaySource) RerunChecks(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	names []string, authorize sourceport.Authorize) ([]string, error) {
	var result []string
	return result, s.answer(ctx, "rerunChecks", []any{rpRemote(pull), deliveryrecords.StringValues(names)}, authorize, &result)
}

func (s *replaySource) CIFailures(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	names []string) ([]sourceport.CIFailure, error) {
	var result []sourceport.CIFailure
	return result, s.answer(ctx, "ciFailures", []any{rpRemote(pull), deliveryrecords.StringValues(names)}, nil, &result)
}

func (s *replaySource) SetTierLabel(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	tier *reviewtier.Tier, authorize sourceport.Authorize) error {
	var label any
	if tier != nil {
		label = string(*tier)
	}
	return s.answer(ctx, "setTierLabel", []any{rpRemote(pull), label}, authorize, nil)
}

func (s *replaySource) UpsertTierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	commentID *string, body string, authorize sourceport.Authorize) (string, error) {
	var result string
	return result, s.answer(ctx, "upsertTierComment", []any{rpRemote(pull), nullText(commentID), body}, authorize, &result)
}

func (s *replaySource) ReviewState(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	miloHeads []string) (*sourceport.PullReviewState, error) {
	var result *sourceport.PullReviewState
	return result, s.answer(ctx, "reviewState", []any{rpRemote(pull), deliveryrecords.StringValues(miloHeads)}, nil, &result)
}

// rpReviewRequest is a review request as the TypeScript service hands it to the provider: required, the
// reviewers by identity and display name, and announce only when false.
func rpReviewRequest(request sourceport.ReviewRequest) *jsjson.Object {
	reviewers := make([]any, len(request.Reviewers))
	for i, reviewer := range request.Reviewers {
		reviewers[i] = jsjson.Obj("identity", reviewer.Identity, "displayName", reviewer.DisplayName)
	}
	object := jsjson.Obj("required", float64(request.Required), "reviewers", reviewers)
	if request.Announce != nil && !*request.Announce {
		object.Set("announce", false)
	}
	return object
}

func (s *replaySource) RequestReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	request sourceport.ReviewRequest, authorize sourceport.Authorize) error {
	return s.answer(ctx, "requestReview", []any{rpRemote(pull), rpReviewRequest(request)}, authorize, nil)
}

func (s *replaySource) WithdrawReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	identities []string, authorize sourceport.Authorize) error {
	return s.answer(ctx, "withdrawReview", []any{rpRemote(pull), deliveryrecords.StringValues(identities)}, authorize, nil)
}

func (s *replaySource) TierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	var result *sourceport.TierComment
	return result, s.answer(ctx, "tierComment", []any{rpRemote(pull)}, nil, &result)
}

func (s *replaySource) Merge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	requiredCI []string, authorize sourceport.Authorize) error {
	return s.answer(ctx, "merge", []any{rpRemote(pull), deliveryrecords.StringValues(requiredCI)}, authorize, nil)
}

func (s *replaySource) CancelMerge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	return s.answer(ctx, "cancelMerge", []any{rpRemote(pull)}, authorize, nil)
}

// replayRunner answers each runner call as the TypeScript runner answered the same call: same operation and input
// as the runtime contract keeps it (keys in any order), after making the lifecycle calls the TypeScript runner
// made, in order.
type replayRunner struct{ w *replayWorld }

var _ runtimeplatform.Runner = (*replayRunner)(nil)

func (r *replayRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	r.w.note("a readiness read the TypeScript service did not make")
	return runtimeplatform.ToolReadiness{}, errors.New("unexpected")
}

func (r *replayRunner) Recover(context.Context, map[string]bool, runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	r.w.note("a recovery the TypeScript service did not make")
	return runtimeplatform.Recovery{}, errors.New("unexpected")
}

// lifecycle makes the recorded lifecycle calls of entry on the caller's lifecycle; a call that fails as the
// TypeScript one did ends the runner call with that failure.
func (r *replayRunner) lifecycle(ctx context.Context, entry *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) error {
	for _, event := range rpList(entry, "lifecycle") {
		switch rpText(event, "event") {
		case "waiting":
			if lifecycle != nil && lifecycle.Waiting != nil {
				if err := lifecycle.Waiting(ctx); err != nil {
					return err
				}
			}
		case "started":
			if lifecycle == nil || lifecycle.Started == nil {
				r.w.note("a started call the Go service gave no callback for")
				continue
			}
			answer, err := lifecycle.Started(ctx, rpText(event, "workId"))
			if want, failed := rpAt(event, "failure").(string); failed {
				if codeOf(err) != domain.Code(want) {
					r.w.note("started failed with %v, TypeScript %s", err, want)
				}
				if err != nil {
					return err
				}
				continue
			}
			if err != nil {
				r.w.note("started failed with %v, TypeScript answered %v", err, rpAt(event, "answer"))
				return err
			}
			if want, _ := rpAt(event, "answer").(float64); want != answer {
				r.w.note("started answered %v, TypeScript %v", answer, want)
			}
		case "modelCalls":
			if lifecycle == nil || lifecycle.ModelCalls == nil {
				continue
			}
			round := rpDecoded[runtimeplatform.ModelCallRound](r.w.t, rpMetadataRound(rpAt(event, "round")))
			lifecycle.ModelCalls(round)
		}
	}
	return nil
}

func (r *replayRunner) call(ctx context.Context, operation string, input any, lifecycle *runtimeplatform.Lifecycle, into any) (*jsjson.Object, error) {
	entry := r.w.take(r.w.runner, operation, input)
	if entry == nil {
		return nil, errors.New("a runner call the TypeScript service did not make")
	}
	if err := r.lifecycle(ctx, entry, lifecycle); err != nil {
		r.w.setClock(entry)
		return nil, err
	}
	if r.w.beforeAnswer != nil {
		r.w.beforeAnswer(ctx, operation, entry)
	}
	return entry, r.w.answered(entry, into)
}

func (r *replayRunner) Perform(ctx context.Context, input any, lifecycle *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	var answer rt.RuntimeWorkResult
	entry, err := r.call(ctx, "perform", input, lifecycle, &answer)
	if err != nil {
		return nil, err
	}
	return &runtimeplatform.WorkResult{RuntimeWorkResult: answer, WorkID: rpText(entry, "answer", "workId")}, nil
}

func (r *replayRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	var answer rt.RuntimeReviewResult
	if _, err := r.call(ctx, "assess", input, lifecycle, &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

func (r *replayRunner) Check(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	var answer rt.RuntimeCheckResult
	if _, err := r.call(ctx, "check", input, lifecycle, &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

// actor is the recorded call's actor as the store holds it; nil for none.
func (w *replayWorld) actor(value any) *cstore.User {
	id, ok := value.(string)
	if !ok {
		return nil
	}
	raw, err := w.store.Get(context.Background(), "users", id)
	if err != nil {
		w.t.Fatal(err)
	}
	user := &cstore.User{ID: id}
	if raw != nil {
		if err := cstore.Decode("users", raw, user); err != nil {
			w.t.Fatal(err)
		}
	}
	return user
}

// rpPull is a recorded pull request as the record the caller passed.
func rpPull(t *testing.T, value any) *Pull {
	t.Helper()
	pull, err := deliveryrecords.Parse[cstore.PullsClass]("pulls", jsjson.MustStringify(value))
	if err != nil {
		t.Fatal(err)
	}
	return pull
}

// rpProject is a recorded project argument, nil for none.
func rpProject(t *testing.T, value any) *cstore.Project {
	t.Helper()
	if deliveryrecords.Nullish(value) {
		return nil
	}
	project := rpDecoded[cstore.Project](t, value)
	return &project
}

// rpRun is a recorded run argument, nil for none.
func rpRun(t *testing.T, value any) *cstore.RunsClass {
	t.Helper()
	if deliveryrecords.Nullish(value) {
		return nil
	}
	run := rpDecoded[cstore.RunsClass](t, value)
	return &run
}

func rpNumber(value any) float64 {
	n, _ := value.(float64)
	return n
}

func rpBool(value any) bool {
	b, _ := value.(bool)
	return b
}

// rpObjectOf is a record's JSON object, nil for none.
func rpObjectOf[T any](record *deliveryhandler.Record[T]) any {
	if record == nil {
		return nil
	}
	return record.Object
}

// rpStep is a recorded validation step: its recorded progress, a detach that never ends while the TypeScript call
// had one, and the record of its progress. A validation run by a control job records it on the running job as the
// TypeScript control jobs wrote it: the job's progress replaced and its updatedAt moved, refused (conflict) once
// the job no longer runs at the revision this step last wrote. A test's own step writes nothing and fails as the
// recorded one did.
func (w *replayWorld) rpStep(t *testing.T, item *jsjson.Object, value any, policyID string) *ValidationStep {
	if deliveryrecords.Nullish(value) {
		return nil
	}
	step := &ValidationStep{}
	if progress := rpAt(value, "progress"); !deliveryrecords.Nullish(progress) {
		decoded := rpDecoded[struct {
			Rows     []cstore.TierValidationRow `json:"rows"`
			Used     *cstore.ReviewRevision     `json:"used"`
			WorkID   *string                    `json:"workId"`
			Since    *float64                   `json:"since"`
			Consumed []string                   `json:"consumed"`
		}](t, progress)
		step.Progress = &ValidationProgress{Rows: decoded.Rows, Used: decoded.Used, WorkID: decoded.WorkID, Since: decoded.Since,
			Consumed: decoded.Consumed}
	}
	if rpBool(rpAt(value, "detach")) {
		step.Detach = context.Background()
	}
	var jobID string
	var revision float64
	raws, err := w.store.List(t.Context(), "controlJobs", nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, raw := range raws {
		job, _ := jsjson.ParseBytes(raw)
		if rpText(job, "action") == "policy_validate" && rpText(job, "targetId") == policyID && rpText(job, "state") == "running" {
			jobID, revision = rpText(job, "id"), rpNumber(rpAt(job, "revision"))
		}
	}
	var recorded []any
	for _, hook := range rpList(item, "hooks") {
		if rpText(hook, "hook") == "step.record" {
			recorded = append(recorded, hook)
		}
	}
	calls := 0
	step.Record = func(ctx context.Context, progress ValidationProgress) error {
		w.record("step.record", jsjson.Obj("progress", progress.Object()))
		calls++
		if jobID == "" {
			if calls > len(recorded) {
				return nil
			}
			if code, failed := rpAt(recorded[calls-1], "failure").(string); failed {
				return domain.NewError(domain.Code(code))
			}
			return nil
		}
		return w.ctx.Store.Atomic(ctx, func(ctx context.Context) error {
			raw, err := w.ctx.Store.Require(ctx, "controlJobs", jobID)
			if err != nil {
				return err
			}
			value, _ := jsjson.ParseBytes(raw)
			current := value.(*jsjson.Object)
			if rpText(current, "state") != "running" || rpNumber(rpAt(current, "revision")) != revision {
				return domain.NewError(domain.Conflict)
			}
			next := current.Clone().Set("progress", progress.Object()).Set("updatedAt", w.ctx.Now())
			stored, err := w.ctx.Store.Put(ctx, "controlJobs", jsjson.MustStringify(next), int64(revision))
			if err != nil {
				return err
			}
			written, _ := jsjson.ParseBytes(stored)
			revision = rpNumber(rpAt(written, "revision"))
			return nil
		})
	}
	return step
}

// rpRuleBasis is a recorded rule basis argument, nil for none.
func rpRuleBasis(value any) *reviewdomain.RuleBasis {
	if deliveryrecords.Nullish(value) {
		return nil
	}
	basis := &reviewdomain.RuleBasis{Tier: cstore.PullTierLabel(rpText(value, "tier")), Fingerprint: rpText(value, "fingerprint")}
	if at, ok := rpAt(value, "at").(float64); ok {
		basis.At = &at
	}
	return basis
}

func rpOptionalText(value string) any {
	if value == "" {
		return nil
	}
	return value
}

// errNoEntryPoint marks a recorded call of an internal TypeScript method the Go service has no method for.
var errNoEntryPoint = errors.New("no Go entry point")

// call makes the recorded call on the Go service and answers its result as a JSON value.
func (w *replayWorld) call(item *jsjson.Object) (any, error) {
	t := w.t
	ctx := t.Context()
	a := w.automation
	args := rpAt(item, "args").(*jsjson.Object)
	arg := func(name string) any { return rpAt(args, name) }
	actor := func() *cstore.User { return w.actor(arg("actor")) }
	str := func(name string) string { return rpText(args, name) }
	switch rpText(item, "call") {
	case "mark":
		example, err := a.Mark(ctx, actor(), str("projectId"), arg("raw"))
		return rpObjectOf(example), err
	case "counterexample":
		example, err := a.Counterexample(ctx, actor(), str("projectId"), str("pullId"), arg("raw"))
		return rpObjectOf(example), err
	case "draft":
		policy, err := a.Draft(ctx, actor(), str("projectId"), arg("raw"))
		return rpObjectOf(policy), err
	case "views":
		var policies []*Policy
		for _, value := range rpList(args, "policies") {
			policy, err := deliveryrecords.Parse[cstore.Policy]("policies", jsjson.MustStringify(value))
			if err != nil {
				t.Fatal(err)
			}
			policies = append(policies, policy)
		}
		views, err := a.Views(ctx, str("projectId"), policies)
		out := []any{}
		for _, view := range views {
			out = append(out, view)
		}
		return out, err
	case "validate":
		policy, err := a.Validate(ctx, actor(), str("projectId"), str("id"), rpNumber(arg("revision")), deliveryrecords.Texts(arg("exampleIds")),
			w.rpStep(t, item, arg("step"), str("id")))
		return rpObjectOf(policy), err
	case "traceCollectedReview":
		a.TraceCollectedReview(ctx, rpDecoded[runtimeplatform.ModelCallRound](t, rpMetadataRound(arg("round"))))
		return nil, nil
	case "activate":
		policy, err := a.Activate(ctx, actor(), str("projectId"), str("id"), rpNumber(arg("revision")))
		return rpObjectOf(policy), err
	case "pause":
		policy, err := a.Pause(ctx, actor(), str("projectId"), str("id"), rpNumber(arg("revision")))
		return rpObjectOf(policy), err
	case "archive":
		policy, err := a.Archive(ctx, actor(), str("projectId"), str("id"), rpNumber(arg("revision")))
		return rpObjectOf(policy), err
	case "setReviewMode":
		project, err := a.SetReviewMode(ctx, actor(), str("projectId"), cstore.ProjectReviewMode(str("mode")), rpNumber(arg("revision")))
		return rpObjectOf(project), err
	case "withdrawAllDisallowed":
		return nil, a.WithdrawAllDisallowed(ctx, actor(), str("projectId"))
	case "afterPullTask":
		return nil, a.AfterPullTask(ctx, rpRun(t, arg("run")))
	case "recordCheck":
		return nil, a.RecordCheck(ctx, str("pullId"), rpRun(t, arg("run")))
	case "isCurrent":
		return a.IsCurrent(ctx, rpPull(t, arg("pull")))
	case "classify":
		pull, err := a.Classify(ctx, actor(), str("projectId"), str("id"))
		return rpObjectOf(pull), err
	case "process":
		pull, err := a.Process(ctx, actor(), str("projectId"), str("id"))
		return rpObjectOf(pull), err
	case "raise":
		pull, err := a.Raise(ctx, actor(), str("projectId"), str("id"), arg("raw"))
		return rpObjectOf(pull), err
	case "withdraw":
		pull, err := a.Withdraw(ctx, actor(), str("projectId"), str("id"))
		return rpObjectOf(pull), err
	case "request":
		return nil, a.Request(ctx, actor(), rpPull(t, arg("pull")))
	case "unheld":
		return a.Unheld(ctx, rpPull(t, arg("pull")), rpProject(t, arg("project")), rpRun(t, arg("delivered")))
	case "unruled":
		return a.Unruled(ctx, rpPull(t, arg("pull")), rpProject(t, arg("project")), rpRun(t, arg("delivered")))
	case "voided":
		return a.Voided(ctx, rpPull(t, arg("pull")), rpProject(t, arg("project")))
	case "withdrawVoided":
		return nil, a.WithdrawVoided(ctx, actor(), str("projectId"), str("id"))
	case "reconciler":
		user, err := a.Reconciler(ctx, rpPull(t, arg("pull")))
		if err != nil || user == nil {
			return nil, err
		}
		raw, err := w.store.Get(ctx, "users", user.ID)
		if err != nil {
			t.Fatal(err)
		}
		value, _ := jsjson.ParseBytes(raw)
		return value, nil
	case "releaseTierLabel":
		return nil, a.ReleaseTierLabel(ctx, actor(), rpPull(t, arg("pull")))
	case "showAdministered":
		return nil, a.ShowAdministered(ctx, str("id"), rpBool(arg("missing")))
	case "merge":
		pull, err := a.Merge(ctx, actor(), str("projectId"), str("id"))
		return rpObjectOf(pull), err
	case "cancelQueued":
		return nil, a.CancelQueued(ctx, actor(), str("projectId"), str("id"))
	case "stopQueued":
		var only map[string]bool
		if ids, ok := arg("only").([]any); ok {
			only = map[string]bool{}
			for _, id := range deliveryrecords.Texts(ids) {
				only[id] = true
			}
		}
		return nil, a.StopQueued(ctx, actor(), str("projectId"), only)
	case "recordMerge":
		return nil, a.RecordMerge(ctx, rpPull(t, arg("pull")))
	// Internal methods a TypeScript test or another feature called directly.
	case "activeRubric":
		active, err := a.activeRubric(ctx, str("projectId"))
		if err != nil || active == nil {
			return nil, err
		}
		return active.Object(), nil
	case "ontologyState":
		remote := rpDecoded[cstore.RemotePull](t, arg("remote"))
		state, err := a.ontologyState(ctx, rpProject(t, arg("project")), &remote)
		var ontology, input any
		if state.ontology != nil {
			ontology = state.ontology
		}
		if state.input != nil {
			input = state.input
		}
		return jsjson.Obj("ontology", ontology, "input", input, "ready", state.ready, "unconfirmed", state.unconfirmed), err
	case "fingerprint":
		remote, _ := arg("remote").(*jsjson.Object)
		return a.fingerprint(ctx, str("projectId"), remote)
	case "record":
		changes, _ := arg("changes").(*jsjson.Object)
		receipt, _ := arg("receipt").(string)
		return nil, a.record(ctx, str("id"), changes, receipt, rpRuleBasis(arg("rule")))
	case "showEnforcement":
		pull, err := a.showEnforcement(ctx, actor(), rpPull(t, arg("pull")))
		return rpObjectOf(pull), err
	case "ineligible":
		reason, err := a.ineligible(ctx, rpProject(t, arg("project")), rpPull(t, arg("pull")), rpRunRecord(t, arg("run")))
		if err != nil || reason == nil {
			return nil, err
		}
		return jsjson.Obj("reason", reason.Reason, "stopped", reason.Stopped), nil
	case "display":
		return nil, a.display(ctx, actor(), rpPull(t, arg("pull")))
	case "invalidateDisplay":
		return nil, a.invalidateDisplay(ctx, actor(), rpPull(t, arg("pull")), str("reason"))
	case "unenforced":
		reason, err := a.unenforced(ctx, rpProject(t, arg("project")), rpPull(t, arg("pull")).Value)
		return rpOptionalText(reason), err
	case "underTierRecord":
		record, err := a.underTierRecord(ctx, str("projectId"))
		return jsjson.Obj("cases", deliveryrecords.StringValues(record.Cases), "contents", deliveryrecords.StringValues(record.Contents)), err
	case "invalidate":
		return nil, a.invalidate(ctx, str("projectId"))
	case "validationContext":
		policy, err := deliveryrecords.Parse[cstore.Policy]("policies", jsjson.MustStringify(arg("policy")))
		if err != nil {
			t.Fatal(err)
		}
		var ids []string
		if list, ok := arg("validationIds").([]any); ok {
			ids = deliveryrecords.Texts(list)
		}
		return a.validationContext(ctx, str("projectId"), policy, ids)
	case "withdrawDisallowed":
		return nil, a.withdrawDisallowed(ctx, actor(), rpPull(t, arg("pull")))
	case "withdrawReview":
		return nil, a.withdrawReview(ctx, actor(), rpProject(t, arg("project")), rpPull(t, arg("pull")))
	case "retract":
		return nil, a.retract(ctx, actor(), rpProject(t, arg("project")), rpPull(t, arg("pull")), deliveryrecords.Texts(arg("keep")))
	case "clearApprovalRule":
		judgment := rpDecoded[cstore.PullTierJudgment](t, arg("judgment"))
		return nil, a.clearApprovalRule(ctx, actor(), rpProject(t, arg("project")), rpPull(t, arg("pull")), &judgment)
	case "count":
		count, err := a.count(ctx, rpProject(t, arg("project")), rpPull(t, arg("pull")).Value, rpNumber(arg("required")))
		if err != nil {
			return nil, err
		}
		return approvalObject(count), nil
	case "applyHalted":
		var capabilities *cstore.Capabilities
		if !deliveryrecords.Nullish(arg("capabilities")) {
			value := rpDecoded[cstore.Capabilities](t, arg("capabilities"))
			capabilities = &value
		}
		reason, err := a.applyHalted(ctx, rpProject(t, arg("project")), capabilities, rpBool(arg("raiseOnly")))
		return rpOptionalText(reason), err
	case "reviewHalted":
		judged := true
		if value, ok := arg("judged").(bool); ok {
			judged = value
		}
		return a.reviewHalted(ctx, actor(), rpProject(t, arg("project")), rpPull(t, arg("pull")), judged, rpBool(arg("raiseOnly")))
	case "showWait":
		var approvals *cstore.ApprovalCount
		if !deliveryrecords.Nullish(arg("approvals")) {
			value := rpDecoded[cstore.ApprovalCount](t, arg("approvals"))
			approvals = &value
		}
		return nil, a.showWait(ctx, str("id"), cstore.PullMergeState(str("state")), deliveryrecords.Texts(arg("reasons")), approvals)
	case "holdUnjudged":
		a.holdUnjudged(ctx, actor(), rpProject(t, arg("project")), rpRun(t, arg("delivered")), str("pullId"), rpBool(arg("announce")))
		return nil, nil
	}
	return nil, errNoEntryPoint
}

// rpRunRecord is a recorded run argument as the record the caller passed.
func rpRunRecord(t *testing.T, value any) *Run {
	t.Helper()
	run, err := deliveryrecords.Parse[cstore.RunsClass]("runs", jsjson.MustStringify(value))
	if err != nil {
		t.Fatal(err)
	}
	return run
}

// rpNormalized is a record's text with the provider's answers it keeps — a pull request's or an example's
// remote, a receipt's result — in sorted key order: the Go server writes them in the generated type's field
// order, the TypeScript one in the order its provider listed them (see docs/go-migration.md). Every other part
// keeps its order.
func rpNormalized(kind, body string) string {
	value, err := jsjson.Parse(body)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return body
	}
	object = object.Clone()
	switch kind {
	case "pulls", "examples":
		if remote, ok := object.Get("remote"); ok {
			sorted, _ := jsjson.Parse(rpCanonical(remote))
			object.Set("remote", sorted)
		}
	case "operations":
		if result, ok := object.Get("result"); ok {
			if text, ok := result.(string); ok {
				if parsed, err := jsjson.Parse(text); err == nil {
					object.Set("result", rpCanonical(parsed))
				}
			}
		}
	}
	return rpJSON(object)
}

// rpNewIDs maps the ids the Go call gave new records to the ids the TypeScript call gave the same records, in id
// order per kind.
func rpNewIDs(before, goAfter, tsAfter map[string]map[string]string) map[string]string {
	mapped := map[string]string{}
	for kind := range goAfter {
		fresh := func(after map[string]map[string]string) []string {
			var ids []string
			for id := range after[kind] {
				if _, ok := before[kind][id]; !ok {
					ids = append(ids, id)
				}
			}
			sort.Strings(ids)
			return ids
		}
		goIDs, tsIDs := fresh(goAfter), fresh(tsAfter)
		for i := range min(len(goIDs), len(tsIDs)) {
			if goIDs[i] != tsIDs[i] {
				mapped[goIDs[i]] = tsIDs[i]
			}
		}
	}
	return mapped
}

func rpRenamed(text string, ids map[string]string) string {
	for from, to := range ids {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

func rpRecordedSet(set map[string][]string) map[string]map[string]string {
	all := map[string]map[string]string{}
	for kind, texts := range set {
		for _, body := range texts {
			record, _ := rpRecordOf(body)
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			all[kind][record.id] = body
		}
	}
	return all
}

// rpFailureOf is a failure as testdata/typescript-automation.json.gz records it: its code, and its kind for
// failures that are no domain error of the call itself.
func rpFailureOf(err error) (any, any) {
	if err == nil {
		return nil, nil
	}
	if errors.Is(err, runtimeplatform.ErrWorkDetached) {
		return "thrown", "detached"
	}
	var infrastructure *runtimeplatform.InfrastructureFailure
	if errors.As(err, &infrastructure) {
		return string(infrastructure.Code), "infrastructure"
	}
	if code := codeOf(err); code != "" {
		return string(code), "domain"
	}
	return "thrown", "thrown"
}

// Every call the TypeScript tests made on the review automation service — tier processing of a pull request, its
// display, reviewer requests and merge, a raise and its withdrawal, examples, rubric drafts, validations,
// activation, pause and archive, the processing mode and its withdrawals, and the control loop's and the service
// wiring's calls — is made again on the Go service from the same records, provider and runner answers and clock: it
// makes the same provider calls and runner calls (with the same lifecycle calls), answers the same result or
// failure, writes the same records byte for byte (the provider's own answers aside, see rpNormalized), records the
// same audit entries and calls the same hooks. The test files are those testdata/typescript-automation.json.gz
// records.
func TestAutomationAsTypeScript(t *testing.T) {
	cases := rpList(rpFixture(), "cases")
	if len(cases) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, value := range cases {
		item := value.(*jsjson.Object)
		t.Run(fmt.Sprintf("%s#%d %s", rpText(item, "test"), i, rpText(item, "call")), func(t *testing.T) {
			t.Parallel()
			rpReplay(t, item)
		})
	}
}

func rpReplay(t *testing.T, item *jsjson.Object) {
	// A TypeScript test may store a record the canonical-record contract refuses (a partial fixture value); the Go
	// store's readers refuse it, so such a call says nothing of the service.
	for kind, texts := range rpState(rpAt(item, "before")) {
		for _, body := range texts {
			if err := cstore.Validate(kind, []byte(body)); err != nil {
				t.Skipf("the TypeScript test stored a %s record outside the contract: %v", kind, err)
			}
		}
	}
	if rpUnprotectedMerge(item) {
		t.Skip("the TypeScript service merged what the contract now leaves to people (2026-12-23); " +
			"TestAGitHubPullWhoseProtectionRequiresFewerApprovalsThanItsTierIsLeftToPeople covers it")
	}
	w := newReplayWorld(t, item)
	result, err := w.call(item)
	if errors.Is(err, errNoEntryPoint) {
		t.Skipf("the TypeScript call %s has no Go entry point", rpText(item, "call"))
	}
	for _, missed := range w.missed {
		t.Errorf("a port call the TypeScript service did not make: %s", missed)
	}
	for _, entries := range [][]*replayEntry{w.source, w.runner} {
		for _, entry := range entries {
			if !entry.used {
				t.Errorf("a port call the Go service did not make: %s %s", rpText(entry.entry, "operation"), rpCanonical(rpAt(entry.entry, "input")))
			}
		}
	}
	code, kind := rpFailureOf(err)
	if want := rpAt(item, "failure"); rpJSON(code) != rpJSON(want) {
		t.Fatalf("failure %v (%v), want %v", code, err, want)
	}
	if want := rpAt(item, "kind"); want != nil && code != nil && rpJSON(kind) != rpJSON(want) {
		t.Errorf("failure kind %v, want %v", kind, want)
	}
	ids := rpCompareAfter(t, w, item)
	if _, ownRecords := rpAt(item, "audits").([]any); err == nil && ownRecords {
		if got, want := rpRenamed(rpCanonical(result), ids), rpCanonical(rpAt(item, "result")); got != want {
			t.Errorf("result\n%s\nwant\n%s", got, want)
		}
	}
}

// rpUnprotectedMerge reports whether the recorded call merged a GitHub pull request whose protection requires fewer
// approvals than its tier, which Milo no longer does (docs/adr/automation/merge/0001-merge.md).
func rpUnprotectedMerge(item *jsjson.Object) bool {
	args := rpAt(item, "args")
	if rpText(item, "call") != "merge" || !slices.ContainsFunc(rpList(item, "source"), func(entry any) bool {
		return rpText(entry, "operation") == "merge"
	}) {
		return false
	}
	record := func(kind, id string) any {
		for _, body := range rpState(rpAt(item, "before"))[kind] {
			value, _ := jsjson.Parse(body)
			if rpText(value, "id") == id {
				return value
			}
		}
		return nil
	}
	if rpText(record("projects", rpText(args, "projectId")), "connection", "provider") != "github" {
		return false
	}
	protection, stated := rpAt(rpList(item, "source")[0], "answer", "requiredApprovals").(float64)
	return stated && protection < rpNumber(rpAt(record("pulls", rpText(args, "id")), "tierJudgment", "requiredApprovals"))
}

// rpCompareAfter compares the records, audit entries and hook calls the Go call left with those the TypeScript
// call left, and answers how the ids of the records the Go call created map to the TypeScript ones.
func rpCompareAfter(t *testing.T, w *replayWorld, item *jsjson.Object) map[string]string {
	t.Helper()
	before := rpRecordedSet(rpState(rpAt(item, "before")))
	goAfter := w.records()
	tsAfter := rpRecordedSet(rpState(rpAt(item, "after")))
	ids := rpNewIDs(before, goAfter, tsAfter)
	mapped := map[string]bool{}
	for _, id := range ids {
		mapped[id] = true
	}
	for _, kind := range rpKinds {
		for id := range tsAfter[kind] {
			if _, ok := goAfter[kind][id]; !ok && !mapped[id] {
				t.Errorf("%s %s: written by TypeScript, not by Go", kind, id)
			}
		}
		for id, body := range goAfter[kind] {
			want, ok := tsAfter[kind][rpRenamed(id, ids)]
			if !ok {
				t.Errorf("%s %s: written by Go, not by TypeScript:\n%s", kind, id, body)
				continue
			}
			if got, want := rpRenamed(rpNormalized(kind, body), ids), rpRecordedNormalized(kind, want); got != want {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got, want)
			}
		}
	}
	if audits, ok := rpAt(item, "audits").([]any); ok {
		var got []any
		var order []string
		for _, audit := range audits {
			if id := rpText(audit, "projectId"); !slices.Contains(order, id) {
				order = append(order, id)
			}
		}
		for id := range goAfter["projects"] {
			if !slices.Contains(order, id) {
				order = append(order, id)
			}
		}
		for _, project := range order {
			entries, err := w.store.History(t.Context(), project, 0, store.PageSize)
			if err != nil {
				t.Fatal(err)
			}
			for _, entry := range entries {
				got = append(got, jsjson.Obj("projectId", project, "actorId", entry.ActorID, "action", entry.Action,
					"targetId", rpRenamed(entry.TargetID, ids), "at", entry.At))
			}
		}
		// What a test's port did while it answered is no part of the call's audits: the recorder leaves its
		// entries out, and the Go test applies its records without them.
		if rpJSON(got) != rpJSON(audits) && !(len(got) == 0 && len(audits) == 0) {
			t.Errorf("audits %s\nwant %s", rpJSON(got), rpJSON(audits))
		}
	}
	var hooks []any
	for _, call := range w.hooks {
		args := jsjson.NewObject()
		for _, key := range call.args.Keys() {
			value, _ := call.args.Get(key)
			if s, ok := value.(string); ok {
				value = rpRenamed(s, ids)
			}
			args.Set(key, value)
		}
		hooks = append(hooks, jsjson.Obj("hook", call.hook, "args", args))
	}
	var want []any
	for _, hook := range rpList(item, "hooks") {
		args := rpAt(hook, "args")
		// The TypeScript service hands a validation round's hook the policy record it holds; the hook reads its id,
		// project and revision.
		if rpText(hook, "hook") == "onValidationRound" {
			policy := rpAt(args, "policy")
			args = jsjson.Obj("policy", jsjson.Obj("id", rpAt(policy, "id"), "projectId", rpAt(policy, "projectId"),
				"revision", rpAt(policy, "revision")), "exampleIds", rpAt(args, "exampleIds"), "round", rpMetadataRound(rpAt(args, "round")))
		}
		want = append(want, jsjson.Obj("hook", rpAt(hook, "hook"), "args", args))
	}
	if rpCanonical(hooks) != rpCanonical(want) && !(len(hooks) == 0 && len(want) == 0) {
		t.Errorf("hooks %s\nwant %s", rpCanonical(hooks), rpCanonical(want))
	}
	return ids
}

// rpJudges reports whether a recorded call made a new judgment of a pull request and wrote no tier comment,
// whose body shows the strength.
func rpJudges(item *jsjson.Object) bool {
	for _, entry := range rpList(item, "source") {
		if strings.Contains(strings.ToLower(rpText(entry, "operation")), "comment") {
			return false
		}
	}
	before := rpRecordedSet(rpState(rpAt(item, "before")))["pulls"]
	for id, body := range rpRecordedSet(rpState(rpAt(item, "after")))["pulls"] {
		value, _ := jsjson.Parse(body)
		judgment, _ := value.(*jsjson.Object).Get("tierJudgment")
		previous := any(nil)
		if prior, ok := before[id]; ok {
			value, _ := jsjson.Parse(prior)
			previous, _ = value.(*jsjson.Object).Get("tierJudgment")
		}
		if judgment != nil && rpJSON(judgment) != rpJSON(previous) {
			return true
		}
	}
	return false
}

// rpWithoutStrength is a pull record without the verification strength its judgment fixed, and that strength
// as its facts fixed it, which the judgment shows.
func rpWithoutStrength(t *testing.T, body string) (string, *jsjson.Object) {
	t.Helper()
	value, err := jsjson.Parse(body)
	if err != nil {
		t.Fatal(err)
	}
	object := value.(*jsjson.Object).Clone()
	var strength, shown *jsjson.Object
	if judgment, ok := object.Get("tierJudgment"); ok && judgment != nil {
		judged := judgment.(*jsjson.Object).Clone()
		if found, ok := judged.Get("verificationStrength"); ok {
			shown = found.(*jsjson.Object)
		}
		judged.Delete("verificationStrength")
		object.Set("tierJudgment", judged)
	}
	if basis, ok := object.Get("tierBasis"); ok && basis != nil {
		based := basis.(*jsjson.Object).Clone()
		if facts, ok := based.Get("facts"); ok && facts != nil {
			fixed := facts.(*jsjson.Object).Clone()
			if found, ok := fixed.Get("verificationStrength"); ok {
				strength = found.(*jsjson.Object)
			}
			fixed.Delete("verificationStrength")
			based.Set("facts", fixed)
		}
		object.Set("tierBasis", based)
	}
	if rpJSON(shown) != rpJSON(strength) {
		t.Errorf("the facts fixed %s, the judgment shows %s", rpJSON(strength), rpJSON(shown))
	}
	return rpNormalized("pulls", rpJSON(object)), strength
}

// The recorded calls that judged a pull request, made again with the project's verification strength fixed: each judgment
// shows the strength its facts fixed (the recorded profiles declare no check kind, so static checks and tests
// are missing and nothing is declared), and every pull record is the recorded one but for it, the tier
// included: a project that declares no kind keeps its tier.
func TestAJudgmentFixesTheVerificationStrengthAndChangesNoTier(t *testing.T) {
	judged := 0
	var made atomic.Int64
	t.Cleanup(func() {
		if made.Load() == 0 {
			t.Error("no recorded classification made a judgment")
		}
	})
	for i, value := range rpList(rpFixture(), "cases") {
		item := value.(*jsjson.Object)
		if rpAt(item, "failure") != nil || judged >= 12 || !rpJudges(item) {
			continue
		}
		valid := true
		for kind, texts := range rpState(rpAt(item, "before")) {
			for _, body := range texts {
				valid = valid && cstore.Validate(kind, []byte(body)) == nil
			}
		}
		if !valid {
			continue
		}
		judged++
		t.Run(fmt.Sprintf("%s#%d", rpText(item, "test"), i), func(t *testing.T) {
			t.Parallel()
			w := newReplayWorld(t, item)
			w.automation.unfixedStrength = false
			if _, err := w.call(item); err != nil {
				t.Fatal(err)
			}
			shown := 0
			defer func() { made.Add(int64(shown)) }()
			goAfter, tsAfter := w.records()["pulls"], rpRecordedSet(rpState(rpAt(item, "after")))["pulls"]
			for id, body := range goAfter {
				want, ok := tsAfter[id]
				if !ok {
					continue
				}
				got, strength := rpWithoutStrength(t, body)
				if got != rpRecordedNormalized("pulls", want) {
					t.Errorf("pull %s:\n%s\nwant\n%s", id, got, rpRecordedNormalized("pulls", want))
				}
				// Only facts this call read fix the strength; a judgment synthesized again from recorded facts, as
				// a raise is, keeps what those facts hold.
				if strength == nil {
					continue
				}
				shown++
				if rpJSON(strength) != `{"kinds":["other"],"missing":["static","test"],"declared":false}` {
					t.Errorf("pull %s shows the strength %s", id, rpJSON(strength))
				}
			}
		})
	}
	if judged == 0 {
		t.Fatal("no recorded classification")
	}
}
