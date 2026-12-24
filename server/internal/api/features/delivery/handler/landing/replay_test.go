package landing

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
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/api/apitest"
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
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

// fixture is what the TypeScript tests' calls on landing and on the pull request tasks' executor recorded: each
// call with the records it started from and ended with, the provider's and the runner's answers, the composed
// hooks' answers, and what it answered and audited: the recorded TypeScript behavior,
// testdata/typescript-landing.json.gz.
var fixture = func() *jsjson.Object {
	file, err := os.Open("testdata/typescript-landing.json.gz")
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
}()

// kinds are the kinds a recorded call reads or writes, in testdata/typescript-landing.json.gz.
var kinds = []string{"users", "memberships", "reviewers", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "policies", "operations", "reviews", "evolutions", "ticketStatuses", "ticketReviews",
	"eventConnections"}

func at(value any, path ...string) any {
	for _, key := range path {
		object, ok := value.(*jsjson.Object)
		if !ok {
			return nil
		}
		value, _ = object.Get(key)
	}
	return value
}

func list(value any, path ...string) []any {
	items, _ := at(value, path...).([]any)
	return items
}

func text(value any, path ...string) string {
	s, _ := at(value, path...).(string)
	return s
}

func asJSON(value any) string { return string(jsjson.MustStringify(value)) }

// canonical is a JSON value's text with every object's keys sorted, so two values are the same whatever order
// their keys were written in; undefined members are left out.
func canonical(value any) string {
	var b strings.Builder
	var write func(value any)
	write = func(value any) {
		switch v := value.(type) {
		case *jsjson.Object:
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

// parsed is a value's JSON as a jsjson value.
func parsed(value any) any {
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

func decoded[T any](t *testing.T, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// state is a recorded record set by kind, each record as its JSON text.
func state(index any) map[string][]string {
	records := list(fixture, "records")
	set := map[string][]string{}
	object := list(fixture, "states")[int(index.(float64))].(*jsjson.Object)
	for _, kind := range object.Keys() {
		for _, item := range list(object, kind) {
			set[kind] = append(set[kind], records[int(item.(float64))].(string))
		}
	}
	return set
}

// recordedRecord is what the replay reads of a record's text: its id, project and revision, whether it is an
// object at all, and whether it is valid UTF-8 (read as bytes, it then parses the same).
type recordedRecord struct {
	id, projectID string
	revision      float64
	object, valid bool
}

var (
	// recordedRecords are the record texts read so far, each parsed once per test process.
	recordedRecords sync.Map // text → recordedRecord
	// normalizedRecords are the recorded records' texts normalized so far, by kind and text.
	normalizedRecords sync.Map // [2]string{kind, text} → string
)

// recordOf is the id, project and revision of a record's text; a text is parsed once per test process, and what
// it answers are values no caller can change for another.
func recordOf(body string) (recordedRecord, error) {
	if known, ok := recordedRecords.Load(body); ok {
		return known.(recordedRecord), nil
	}
	value, err := jsjson.Parse(body)
	if err != nil {
		return recordedRecord{}, err
	}
	object, isObject := value.(*jsjson.Object)
	record := recordedRecord{id: text(value, "id"), object: isObject, valid: utf8.ValidString(body)}
	if isObject {
		record.projectID, _ = object.String("projectId")
		record.revision, _ = object.Number("revision")
	}
	recordedRecords.Store(body, record)
	return record, nil
}

// recordedNormalized is normalized of a recorded record's text, worked out once per kind and text.
func recordedNormalized(kind, body string) string {
	key := [2]string{kind, body}
	if known, ok := normalizedRecords.Load(key); ok {
		return known.(string)
	}
	out := normalized(kind, body)
	normalizedRecords.Store(key, out)
	return out
}

// seedState writes every record of a set at its recorded revision, as its current revision.
func seedState(t *testing.T, db *apitest.Database, set map[string][]string) {
	t.Helper()
	pool := db.Pool(1)
	defer pool.Close()
	batch := &pgx.Batch{}
	for kind, texts := range set {
		for _, body := range texts {
			record, err := recordOf(body)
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

// replayed is one recorded port answer.
type replayed struct {
	entry *jsjson.Object
	used  bool
}

// world is what one replayed call runs on: a store of the test's own holding the records the recorded call
// started from and the project credentials, a context over it whose clock stands at the call's time and moves
// to each recorded answer's, the recorded provider and runner, the Go delivery and runs services, landing and
// the pull request tasks' executor.
type world struct {
	t        *testing.T
	db       *apitest.Database
	store    *store.Store
	ctx      *platform.Context
	delivery *deliveryhandler.Delivery
	runs     *runshandler.Runs
	landing  *Landing
	tasks    *PullTasks

	mu       sync.Mutex
	now      int64
	source   []*replayed
	runner   []*replayed
	hookList []*replayed
	missed   []string
	hooks    []hookCall
	// answers are the recorded runner answers, by the result the fake answered.
	answers map[*runtimeplatform.WorkResult]*jsjson.Object
}

// hookCall is one call of a composed hook, as the recording describes it.
type hookCall struct {
	hook string
	args *jsjson.Object
}

func (w *world) note(format string, args ...any) {
	w.mu.Lock()
	w.missed = append(w.missed, fmt.Sprintf(format, args...))
	w.mu.Unlock()
}

func (w *world) clock() int64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.now
}

func (w *world) setClock(entry *jsjson.Object) {
	if now, ok := at(entry, "now").(float64); ok {
		w.mu.Lock()
		w.now = int64(now)
		w.mu.Unlock()
	}
}

// take is the first unused recorded entry of the operation whose input reads as input (keys in any order).
func (w *world) take(entries []*replayed, operation string, input any) *jsjson.Object {
	w.mu.Lock()
	defer w.mu.Unlock()
	key := canonical(input)
	for _, item := range entries {
		if !item.used && text(item.entry, "operation") == operation && canonical(at(item.entry, "input")) == key {
			item.used = true
			return item.entry
		}
	}
	var recorded []string
	for _, item := range entries {
		if text(item.entry, "operation") == operation {
			recorded = append(recorded, fmt.Sprintf("used=%v %s", item.used, canonical(at(item.entry, "input"))))
		}
	}
	w.missed = append(w.missed, fmt.Sprintf("%s %s; recorded: %s", operation, key, strings.Join(recorded, " | ")))
	return nil
}

func newWorld(t *testing.T, item *jsjson.Object) *world {
	t.Helper()
	return newEditedWorld(t, item, nil)
}

// newEditedWorld is newWorld with each record the call started from changed by edit first (nil for none).
func newEditedWorld(t *testing.T, item *jsjson.Object, edit func(kind string, record *jsjson.Object)) *world {
	t.Helper()
	db := apitest.NewDatabase(t)
	set := state(at(item, "before"))
	if edit != nil {
		for kind, texts := range set {
			for i, body := range texts {
				value, _ := jsjson.Parse(body)
				edit(kind, value.(*jsjson.Object))
				texts[i] = asJSON(value)
			}
		}
	}
	seedState(t, db, set)
	s := db.Store()
	secrets := at(fixture, "secrets").(*jsjson.Object)
	err := s.Atomic(t.Context(), func(ctx context.Context) error {
		for _, body := range state(at(item, "before"))["projects"] {
			project, _ := jsjson.Parse(body)
			id := text(project, "connection", "credentialId")
			secret, ok := at(secrets, id).(*jsjson.Object)
			if !ok || text(secret, "projectId") != text(project, "id") {
				continue
			}
			var credential store.Credential
			if err := json.Unmarshal(jsjson.MustStringify(at(secret, "credential")), &credential); err != nil {
				return err
			}
			if err := s.SaveSecret(ctx, text(secret, "projectId"), id, credential); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		t.Fatal(err)
	}
	w := &world{t: t, db: db, store: s, answers: map[*runtimeplatform.WorkResult]*jsjson.Object{}}
	now, _ := item.Number("now")
	w.now = int64(now)
	for _, entry := range list(item, "source") {
		w.source = append(w.source, &replayed{entry: entry.(*jsjson.Object)})
	}
	for _, entry := range list(item, "runner") {
		w.runner = append(w.runner, &replayed{entry: entry.(*jsjson.Object)})
	}
	for _, entry := range list(item, "hooks") {
		w.hookList = append(w.hookList, &replayed{entry: entry.(*jsjson.Object)})
	}
	trackers := recordedTrackers{w: w, answers: map[string]events.Capabilities{}}
	if recorded, ok := at(item, "capabilities").(*jsjson.Object); ok {
		for _, provider := range recorded.Keys() {
			value, _ := recorded.Get(provider)
			trackers.answers[provider] = decoded[capabilityFlags](t, value).capabilities()
		}
	}
	c, err := platform.NewContext(platform.Dependencies{Store: s, Source: &recordedSource{w}, Runner: &recordedRunner{w}, Events: trackers,
		DecisionBasis: requestshandler.RelevantDecisionBasis, Now: w.clock})
	if err != nil {
		t.Fatal(err)
	}
	w.ctx = c
	tickets := ticketshandler.Waits{Ctx: c}
	w.delivery = deliveryhandler.NewDelivery(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), tickets)
	w.delivery.OnMerged = func(_ context.Context, pull *Pull, first bool) error {
		w.record("onMerged", jsjson.Obj("pull", pull.Value.ID, "first", first))
		return nil
	}
	w.delivery.ReleaseTierLabel = func(_ context.Context, actor *cstore.User, pull *Pull) error {
		w.record("releaseTierLabel", jsjson.Obj("actor", actor.ID, "pull", pull.Value.ID))
		return nil
	}
	w.delivery.OnEnded = func(run *Run) { w.record("onEnded", jsjson.Obj("run", run.Value.ID)) }
	w.runs = runshandler.NewRuns(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), reviewhandler.AcceptReview)
	w.runs.OnEnded = func(run *cstore.RunsClass, _ *float64, _ float64, _, _ bool) {
		w.record("runs.onEnded", jsjson.Obj("run", run.ID))
	}
	w.landing = NewLanding(c, w.delivery, w.runs, tickets)
	w.tasks = NewPullTasks(c, reviewInputs{w})
	w.tasks.resultObject = func(result *runtimeplatform.WorkResult) *jsjson.Object {
		w.mu.Lock()
		defer w.mu.Unlock()
		if answer, ok := w.answers[result]; ok {
			return answer
		}
		object, _ := parsed(result.RuntimeWorkResult).(*jsjson.Object)
		return object
	}
	return w
}

func (w *world) record(hook string, args *jsjson.Object) {
	w.mu.Lock()
	w.hooks = append(w.hooks, hookCall{hook: hook, args: args})
	w.mu.Unlock()
}

// capabilityFlags are a tracker's capabilities as the TypeScript connectors answer them.
type capabilityFlags struct {
	Creatable, Intake, Poll, Tickets, Reread bool
	WriteBack                                bool `json:"writeBack"`
	LabelProgress                            bool `json:"labelProgress"`
	TicketReviewSection                      bool `json:"ticketReviewSection"`
	TicketReviewLabel                        bool `json:"ticketReviewLabel"`
}

func (f capabilityFlags) capabilities() events.Capabilities {
	return events.Capabilities{Creatable: f.Creatable, Intake: f.Intake, Poll: f.Poll, Tickets: f.Tickets,
		Reread: f.Reread, WriteBack: f.WriteBack, LabelProgress: f.LabelProgress, TicketReviewSection: f.TicketReviewSection,
		TicketReviewLabel: f.TicketReviewLabel}
}

// recordedTrackers answer the trackers' capabilities as the TypeScript connectors answered them during the
// recorded call; a recorded call makes no other tracker call.
type recordedTrackers struct {
	w       *world
	answers map[string]events.Capabilities
}

func (r recordedTrackers) Capabilities(provider string) events.Capabilities {
	answer, ok := r.answers[provider]
	if !ok {
		r.w.note("tracker capabilities of %s, which the TypeScript service did not read", provider)
		return events.NoCapabilities
	}
	return answer
}

func (r recordedTrackers) unexpected(call string) error {
	r.w.note("a tracker call %s", call)
	return errors.New("an unexpected tracker call")
}

func (r recordedTrackers) Poll(context.Context, cstore.EventConnection, events.Credential, events.PollOptions) (*events.PollResult, error) {
	return nil, r.unexpected("poll")
}

func (r recordedTrackers) FetchIssues(context.Context, cstore.EventConnection, events.Credential, []string, map[string]string, *float64) ([]events.IncomingEvent, error) {
	return nil, r.unexpected("fetchIssues")
}

func (r recordedTrackers) TicketAccess(context.Context, cstore.EventConnection, events.Credential) (events.TicketAccess, error) {
	return events.TicketAccess{}, r.unexpected("ticketAccess")
}

func (r recordedTrackers) TicketWrite(context.Context, cstore.EventConnection, events.Credential, events.TicketWrite,
	events.TicketTransitionSending) (events.TicketWriteOutcome, error) {
	return events.TicketWriteOutcome{}, r.unexpected("ticketWrite")
}

func (r recordedTrackers) TicketReview(context.Context, cstore.EventConnection, events.Credential, events.TicketReviewWrite) (events.TicketReviewWriteResult, error) {
	return events.TicketReviewWriteResult{}, r.unexpected("ticketReview")
}

// reviewInputs answer the review inputs as the TypeScript review feature answered them, in order.
type reviewInputs struct{ w *world }

func (r reviewInputs) answer(hook string, args *jsjson.Object) any {
	w := r.w
	w.record(hook, args)
	w.mu.Lock()
	defer w.mu.Unlock()
	for _, item := range w.hookList {
		if !item.used && text(item.entry, "hook") == hook {
			item.used = true
			return at(item.entry, "answer")
		}
	}
	return nil
}

func (r reviewInputs) ActiveRubric(_ context.Context, projectID string) (any, error) {
	answer := r.answer("activeRubric", jsjson.Obj("projectId", projectID))
	if deliveryrecords.Nullish(answer) {
		return nil, nil
	}
	return at(answer, "rubric"), nil
}

func (r reviewInputs) Ontology(_ context.Context, project *cstore.Project, remote *cstore.RemotePull) (any, error) {
	return r.answer("ontology", jsjson.Obj("project", project.ID, "remote", parsed(remote))), nil
}

// apply writes the records of a recorded state the store holds at an earlier revision, and those of the kinds
// the services never create that it lacks, and removes the memberships the state no longer has: what a test's
// port or a lifecycle callback changed while the port answered, such as a revoked role or a run put back to wait.
func (w *world) apply(index any) {
	set := state(index)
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
			} else if kind == "pulls" || kind == "operations" || kind == "runs" {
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
		kept[text(value, "id")] = true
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
func (w *world) records() map[string]map[string]string {
	all := map[string]map[string]string{}
	for _, kind := range kinds {
		raws, err := w.store.List(context.Background(), store.Kind(kind), nil)
		if err != nil {
			w.note("listing %s: %v", kind, err)
			continue
		}
		for _, raw := range raws {
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			if known, ok := recordedRecords.Load(string(raw)); ok && known.(recordedRecord).valid {
				all[kind][known.(recordedRecord).id] = string(raw)
				continue
			}
			value, _ := jsjson.ParseBytes(raw)
			all[kind][text(value, "id")] = string(raw)
		}
	}
	return all
}

// failure is a recorded failure as the Go port fails: its code and the kind of failure
// testdata/typescript-landing.json.gz names.
func failure(entry *jsjson.Object) error {
	code, ok := at(entry, "failure").(string)
	if !ok {
		return nil
	}
	switch text(entry, "kind") {
	case "detached":
		return runtimeplatform.ErrWorkDetached
	case "infrastructure":
		return &runtimeplatform.InfrastructureFailure{Code: domain.Code(code)}
	case "commitLimit":
		return &sourceport.CommitLimitExceeded{}
	case "template:parse":
		return &profiledomain.TemplateError{Phase: profiledomain.TemplateParse}
	case "template:render":
		return &profiledomain.TemplateError{Phase: profiledomain.TemplateRender}
	}
	if at(entry, "limit") == true {
		return &sourceport.CommitLimitExceeded{}
	}
	if code == "thrown" {
		return errors.New("the port failed")
	}
	return domain.NewError(domain.Code(code))
}

// answered is what a port answers for a recorded entry: it changes the records as the TypeScript test's port or
// lifecycle callbacks did, moves the clock, and answers the recorded failure or decodes the recorded answer.
func (w *world) answered(entry *jsjson.Object, into any) error {
	if index, ok := at(entry, "afterAnswer").(float64); ok {
		w.apply(index)
	}
	w.setClock(entry)
	if err := failure(entry); err != nil {
		return err
	}
	if into == nil {
		return nil
	}
	return json.Unmarshal(jsjson.MustStringify(at(entry, "answer")), into)
}

// recordedSource answers each source call as the TypeScript provider answered the same call: same operation and
// arguments (keys in any order), the first such call not yet answered. A call the TypeScript service did not
// make fails.
type recordedSource struct{ w *world }

var _ sourceport.Port = (*recordedSource)(nil)

func (s *recordedSource) answer(ctx context.Context, operation string, input []any, authorize sourceport.Authorize, into any) error {
	w := s.w
	entry := w.take(w.source, operation, input)
	if entry == nil {
		return errors.New("a source call the TypeScript service did not make")
	}
	if index, ok := at(entry, "beforeAuthorize").(float64); ok {
		w.apply(index)
	}
	if authorized, ok := at(entry, "authorized").(string); ok && authorize != nil {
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

func remoteValue(pull *cstore.RemotePull) any { return parsed(pull) }

func (s *recordedSource) Probe(ctx context.Context, _ sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	var result *sourceport.ProbeResult
	return result, s.answer(ctx, "probe", []any{}, nil, &result)
}

func (s *recordedSource) Snapshot(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, sha string) (*rt.RuntimeSnapshot, error) {
	var result *rt.RuntimeSnapshot
	return result, s.answer(ctx, "snapshot", []any{sha}, nil, &result)
}

func (s *recordedSource) Pull(ctx context.Context, _ sourceport.Target, _ sourceport.Credential, remoteID string) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "pull", []any{remoteID}, nil, &result)
}

func (s *recordedSource) FindPull(ctx context.Context, _ sourceport.Target, _ sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "findPull", []any{branch}, nil, &result)
}

func (s *recordedSource) BranchPulls(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) ([]sourceport.BranchPull, error) {
	var result []sourceport.BranchPull
	return result, s.answer(ctx, "branchPulls", []any{branch}, nil, &result)
}

func (s *recordedSource) ReadBranch(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, branch string) (*string, error) {
	var result *string
	return result, s.answer(ctx, "readBranch", []any{branch}, nil, &result)
}

func (s *recordedSource) ContainsCommit(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, version, commit string) (*bool, error) {
	var result *bool
	return result, s.answer(ctx, "containsCommit", []any{version, commit}, nil, &result)
}

func (s *recordedSource) VerifyReviewer(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	var result *sourceport.ReviewerCheck
	return result, s.answer(ctx, "verifyReviewer", []any{identity}, nil, &result)
}

// publishInput is a publication as the TypeScript service hands it to the provider.
func publishInput(input sourceport.PublishInput) *jsjson.Object {
	object := jsjson.Obj("taskId", input.TaskID, "branch", input.Branch, "baseSha", input.BaseSHA,
		"expectedHead", nullText(input.ExpectedHead))
	if input.ExpectedPull != nil {
		object.Set("expectedPull", *input.ExpectedPull)
	}
	changes := make([]any, len(input.Changes))
	for i, change := range input.Changes {
		changes[i] = parsed(change)
	}
	return object.Set("changes", changes).Set("title", input.Title).Set("body", input.Body).Set("draft", input.Draft)
}

func (s *recordedSource) Publish(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, input sourceport.PublishInput,
	authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	var result *cstore.RemotePull
	return result, s.answer(ctx, "publish", []any{publishInput(input)}, authorize, &result)
}

func (s *recordedSource) RerunChecks(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	names []string, authorize sourceport.Authorize) ([]string, error) {
	var result []string
	return result, s.answer(ctx, "rerunChecks", []any{remoteValue(pull), deliveryrecords.StringValues(names)}, authorize, &result)
}

func (s *recordedSource) CIFailures(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	names []string) ([]sourceport.CIFailure, error) {
	var result []sourceport.CIFailure
	return result, s.answer(ctx, "ciFailures", []any{remoteValue(pull), deliveryrecords.StringValues(names)}, nil, &result)
}

func (s *recordedSource) SetTierLabel(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	tier *reviewtier.Tier, authorize sourceport.Authorize) error {
	return s.answer(ctx, "setTierLabel", []any{remoteValue(pull), tier}, authorize, nil)
}

func (s *recordedSource) UpsertTierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	commentID *string, body string, authorize sourceport.Authorize) (string, error) {
	var result string
	return result, s.answer(ctx, "upsertTierComment", []any{remoteValue(pull), nullText(commentID), body}, authorize, &result)
}

func (s *recordedSource) ReviewState(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	miloHeads []string) (*sourceport.PullReviewState, error) {
	var result *sourceport.PullReviewState
	return result, s.answer(ctx, "reviewState", []any{remoteValue(pull), deliveryrecords.StringValues(miloHeads)}, nil, &result)
}

func (s *recordedSource) RequestReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	_ sourceport.ReviewRequest, authorize sourceport.Authorize) error {
	return s.answer(ctx, "requestReview", []any{remoteValue(pull)}, authorize, nil)
}

func (s *recordedSource) WithdrawReview(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	identities []string, authorize sourceport.Authorize) error {
	return s.answer(ctx, "withdrawReview", []any{remoteValue(pull), deliveryrecords.StringValues(identities)}, authorize, nil)
}

func (s *recordedSource) TierComment(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull) (*sourceport.TierComment, error) {
	var result *sourceport.TierComment
	return result, s.answer(ctx, "tierComment", []any{remoteValue(pull)}, nil, &result)
}

func (s *recordedSource) Merge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	requiredCI []string, authorize sourceport.Authorize) error {
	return s.answer(ctx, "merge", []any{remoteValue(pull), deliveryrecords.StringValues(requiredCI)}, authorize, nil)
}

func (s *recordedSource) CancelMerge(ctx context.Context, _ cstore.SourceConnection, _ sourceport.Credential, pull *cstore.RemotePull,
	authorize sourceport.Authorize) error {
	return s.answer(ctx, "cancelMerge", []any{remoteValue(pull)}, authorize, nil)
}

// recordedRunner answers each runner call as the TypeScript runner answered the same call: same operation and
// input as the runtime contract keeps it (keys in any order).
type recordedRunner struct{ w *world }

var _ runtimeplatform.Runner = (*recordedRunner)(nil)

func (r *recordedRunner) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	r.w.note("a readiness read the TypeScript service did not make")
	return runtimeplatform.ToolReadiness{}, errors.New("unexpected")
}

func (r *recordedRunner) Recover(context.Context, map[string]bool, runtimeplatform.CollectedRounds) (runtimeplatform.Recovery, error) {
	r.w.note("a recovery the TypeScript service did not make")
	return runtimeplatform.Recovery{}, errors.New("unexpected")
}

func (r *recordedRunner) call(operation string, input any, into any) (*jsjson.Object, error) {
	entry := r.w.take(r.w.runner, operation, input)
	if entry == nil {
		return nil, errors.New("a runner call the TypeScript service did not make")
	}
	return entry, r.w.answered(entry, into)
}

func (r *recordedRunner) Perform(_ context.Context, input any, _ *runtimeplatform.Lifecycle) (*runtimeplatform.WorkResult, error) {
	var answer rt.RuntimeWorkResult
	entry, err := r.call("perform", input, &answer)
	if err != nil {
		return nil, err
	}
	result := &runtimeplatform.WorkResult{RuntimeWorkResult: answer, WorkID: text(entry, "answer", "workId")}
	r.w.mu.Lock()
	r.w.answers[result], _ = at(entry, "answer").(*jsjson.Object)
	r.w.mu.Unlock()
	return result, nil
}

func (r *recordedRunner) Assess(_ context.Context, input *jsjson.Object, _ *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	var answer rt.RuntimeReviewResult
	if _, err := r.call("assess", input, &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

func (r *recordedRunner) Check(_ context.Context, input *jsjson.Object, _ *runtimeplatform.Lifecycle) (*rt.RuntimeCheckResult, error) {
	var answer rt.RuntimeCheckResult
	if _, err := r.call("check", input, &answer); err != nil {
		return nil, err
	}
	return &answer, nil
}

// actor is the recorded call's actor as the store holds it.
func (w *world) actor(id string) *cstore.User {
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

// pullOf is a recorded pull request as the record the caller passed.
func pullOf(t *testing.T, value any) *Pull {
	t.Helper()
	pull, err := deliveryrecords.Parse[cstore.PullsClass]("pulls", jsjson.MustStringify(value))
	if err != nil {
		t.Fatal(err)
	}
	return pull
}

// outcomeObject is a pull request task's answer as a JSON value, its members as the TypeScript tasks answer them.
func outcomeObject(outcome *runshandler.PullTaskOutcome) any {
	if outcome == nil {
		return nil
	}
	object := jsjson.Obj("checks", parsed(outcome.Checks))
	if outcome.Checks == nil {
		object.Set("checks", []any{})
	}
	if outcome.PullReview != nil {
		object.Set("pullReview", parsed(outcome.PullReview))
	}
	if outcome.Changes != nil {
		object.Set("changes", parsed(outcome.Changes))
	}
	nullable := func(value any, present bool) any {
		if !present {
			return nil
		}
		return parsed(value)
	}
	object.Set("model", nullable(outcome.Model, outcome.Model != nil)).Set("toolVersion", nullable(outcome.ToolVersion, outcome.ToolVersion != nil)).
		Set("usage", nullable(outcome.Usage, outcome.Usage != nil))
	if outcome.Attempts != nil {
		object.Set("attempts", parsed(outcome.Attempts))
	}
	return object
}

// call makes the recorded call on the Go service and answers its result as a JSON value.
func (w *world) call(item *jsjson.Object) (any, error) {
	t := w.t
	ctx := t.Context()
	args := at(item, "args").(*jsjson.Object)
	switch text(item, "call") {
	case "consider":
		project := decoded[cstore.Project](t, at(args, "project"))
		return nil, w.landing.Consider(ctx, w.actor(text(args, "actor")), &project, pullOf(t, at(args, "pull")))
	case "integrates":
		project := decoded[cstore.Project](t, at(args, "project"))
		return w.landing.Integrates(ctx, &project, pullOf(t, at(args, "pull")))
	case "repaired":
		run := decoded[cstore.RunsClass](t, at(args, "run"))
		return nil, w.landing.Repaired(ctx, w.actor(text(args, "actor")), &run)
	case "resolved":
		run := decoded[cstore.RunsClass](t, at(args, "run"))
		return nil, w.landing.Resolved(ctx, w.actor(text(args, "actor")), &run)
	case "execute":
		run := decoded[cstore.RunsClass](t, at(args, "run"))
		outcome, err := w.tasks.Run(ctx, &run, &runtimeplatform.Lifecycle{})
		return outcomeObject(outcome), err
	}
	t.Fatalf("an unknown call %s", text(item, "call"))
	return nil, nil
}

// normalized is a record's text with the provider's answers it keeps — a pull request's remote, a receipt's
// result — in sorted key order: the Go server writes them in the generated type's field order, the TypeScript
// one in the order its provider listed them (see docs/go-migration.md). Every other part keeps its order.
func normalized(kind, body string) string {
	value, err := jsjson.Parse(body)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return body
	}
	object = object.Clone()
	switch kind {
	case "pulls":
		if remote, ok := object.Get("remote"); ok {
			sorted, _ := jsjson.Parse(canonical(remote))
			object.Set("remote", sorted)
		}
	case "operations":
		if result, ok := object.Get("result"); ok {
			if text, ok := result.(string); ok {
				if parsed, err := jsjson.Parse(text); err == nil {
					object.Set("result", canonical(parsed))
				}
			}
		}
	}
	return asJSON(object)
}

// newIDs maps the ids the Go call gave new records to the ids the TypeScript call gave the same records, in id
// order per kind.
func newIDs(before, goAfter, tsAfter map[string]map[string]string) map[string]string {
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

func renamed(text string, ids map[string]string) string {
	for from, to := range ids {
		text = strings.ReplaceAll(text, from, to)
	}
	return text
}

func recordedSet(set map[string][]string) map[string]map[string]string {
	all := map[string]map[string]string{}
	for kind, texts := range set {
		for _, body := range texts {
			record, _ := recordOf(body)
			if all[kind] == nil {
				all[kind] = map[string]string{}
			}
			all[kind][record.id] = body
		}
	}
	return all
}

// failureOf is a failure as testdata/typescript-landing.json.gz records it: its code, and its kind for failures
// that are no domain error of the call itself.
func failureOf(err error) (any, any) {
	if err == nil {
		return nil, nil
	}
	if errors.Is(err, runtimeplatform.ErrWorkDetached) {
		return "thrown", "detached"
	}
	var template *profiledomain.TemplateError
	if errors.As(err, &template) {
		return "thrown", "template:" + string(template.Phase)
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

// Every call the TypeScript tests made on landing — passes over a pull request, the judgement whether landing
// integrates it, and the follow-ups of finished CI repair and conflict-resolution rounds — and on the pull
// request tasks' executor is made again on the Go services from the same records, provider and runner answers
// and clock: it makes the same provider and runner calls (a runner input as the runtime contract keeps it,
// byte for byte once keys are sorted), answers the same result or failure, writes the same records byte for byte
// (the provider's own answers aside, see normalized), records the same audit entries and calls the same hooks.
// The test files are those testdata/typescript-landing.json.gz records.
func TestLandingAsTypeScript(t *testing.T) {
	cases := list(fixture, "cases")
	if len(cases) == 0 {
		t.Fatal("no recorded calls")
	}
	for i, value := range cases {
		item := value.(*jsjson.Object)
		t.Run(fmt.Sprintf("%s#%d %s", text(item, "test"), i, text(item, "call")), func(t *testing.T) {
			t.Parallel()
			replayCase(t, item)
		})
	}
}

func replayCase(t *testing.T, item *jsjson.Object) {
	// A TypeScript test may store a record the canonical-record contract refuses (a partial fixture value); the
	// Go store's readers refuse it, so such a call says nothing of the service.
	for kind, texts := range state(at(item, "before")) {
		for _, body := range texts {
			if err := cstore.Validate(kind, []byte(body)); err != nil {
				t.Skipf("the TypeScript test stored a %s record outside the contract: %v", kind, err)
			}
		}
	}
	w := newWorld(t, item)
	result, err := w.call(item)
	for _, missed := range w.missed {
		t.Errorf("a port call the TypeScript service did not make: %s", missed)
	}
	for _, entries := range [][]*replayed{w.source, w.runner} {
		for _, entry := range entries {
			if !entry.used {
				t.Errorf("a port call the Go service did not make: %s %s", text(entry.entry, "operation"), canonical(at(entry.entry, "input")))
			}
		}
	}
	code, kind := failureOf(err)
	if want := at(item, "failure"); asJSON(code) != asJSON(want) {
		t.Fatalf("failure %v (%v), want %v", code, err, want)
	}
	if want := at(item, "kind"); want != nil && code != nil && asJSON(kind) != asJSON(want) && !(want == "domain" && kind == "domain") {
		t.Errorf("failure kind %v, want %v", kind, want)
	}
	ids := compareAfter(t, w, item)
	if _, ownRecords := at(item, "audits").([]any); err == nil && ownRecords {
		if got, want := renamed(canonical(result), ids), canonical(at(item, "result")); got != want {
			t.Errorf("result\n%s\nwant\n%s", got, want)
		}
	}
}

// compareAfter compares the records, audit entries and hook calls the Go call left with those the TypeScript
// call left, and answers how the ids of the records the Go call created map to the TypeScript ones.
func compareAfter(t *testing.T, w *world, item *jsjson.Object) map[string]string {
	t.Helper()
	before := recordedSet(state(at(item, "before")))
	goAfter := w.records()
	tsAfter := recordedSet(state(at(item, "after")))
	ids := newIDs(before, goAfter, tsAfter)
	mapped := map[string]bool{}
	for _, id := range ids {
		mapped[id] = true
	}
	for _, kind := range kinds {
		for id := range tsAfter[kind] {
			if _, ok := goAfter[kind][id]; !ok && !mapped[id] {
				t.Errorf("%s %s: written by TypeScript, not by Go", kind, id)
			}
		}
		for id, body := range goAfter[kind] {
			want, ok := tsAfter[kind][renamed(id, ids)]
			if !ok {
				t.Errorf("%s %s: written by Go, not by TypeScript:\n%s", kind, id, body)
				continue
			}
			if got, want := renamed(normalized(kind, body), ids), recordedNormalized(kind, want); got != want {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got, want)
			}
		}
	}
	if audits, ok := at(item, "audits").([]any); ok {
		var got []any
		var order []string
		for _, audit := range audits {
			if id := text(audit, "projectId"); !slices.Contains(order, id) {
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
					"targetId", renamed(entry.TargetID, ids), "at", entry.At))
			}
		}
		// What a test's port changed while it answered was audited as that change, which the Go test makes
		// without its audit entry.
		if injected(item) {
			var own []any
			for _, audit := range audits {
				if slices.Contains(ownActions, text(audit, "action")) {
					own = append(own, audit)
				}
			}
			audits = own
		}
		if asJSON(got) != asJSON(audits) && !(len(got) == 0 && len(audits) == 0) {
			t.Errorf("audits %s\nwant %s", asJSON(got), asJSON(audits))
		}
	}
	var hooks []any
	for _, call := range w.hooks {
		args := jsjson.NewObject()
		for _, key := range call.args.Keys() {
			value, _ := call.args.Get(key)
			if s, ok := value.(string); ok {
				value = renamed(s, ids)
			}
			args.Set(key, value)
		}
		hooks = append(hooks, jsjson.Obj("hook", call.hook, "args", args))
	}
	var want []any
	for _, hook := range list(item, "hooks") {
		want = append(want, jsjson.Obj("hook", at(hook, "hook"), "args", at(hook, "args")))
	}
	if canonical(hooks) != canonical(want) && !(len(hooks) == 0 && len(want) == 0) {
		t.Errorf("hooks %s\nwant %s", canonical(hooks), canonical(want))
	}
	return ids
}

// ownActions are the audit actions the services a recorded call runs record.
var ownActions = []string{"external.admitted", "publication.recorded", "pull.integrated", "pull.ci_repaired", "pull.ci_rerun",
	"run.queued"}

// injected reports whether a test's port changed records while it answered the recorded call.
func injected(item *jsjson.Object) bool {
	for _, entries := range [][]any{list(item, "source"), list(item, "runner")} {
		for _, entry := range entries {
			if at(entry, "beforeAuthorize") != nil || at(entry, "afterAnswer") != nil {
				return true
			}
		}
	}
	return false
}
