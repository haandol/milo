package deliveryhandler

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
	"unicode/utf8"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
	"github.com/jackc/pgx/v5"
)

// services are the calls the TypeScript tests made on the delivery service, each with the records it started from
// and ended with, the provider's answers, the ticket waits and hooks, and what it answered and audited (the
// recorded TypeScript behavior, testdata/typescript-delivery-services.json.gz).
var services = func() *jsjson.Object {
	file, err := os.Open("testdata/typescript-delivery-services.json.gz")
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

// serviceKinds are the kinds a recorded call reads or writes, in testdata/typescript-delivery-services.json.gz.
var serviceKinds = []string{"users", "memberships", "projects", "profiles", "baselines", "ontologies", "requests",
	"decisions", "runs", "pulls", "operations", "evolutions", "ticketStatuses", "ticketReviews"}

// state is a recorded record set by kind, each record as its JSON text.
func state(index any) map[string][]string {
	records := list(services, "records")
	set := map[string][]string{}
	object := list(services, "states")[int(index.(float64))].(*jsjson.Object)
	for _, kind := range object.Keys() {
		for _, at := range list(object, kind) {
			set[kind] = append(set[kind], records[int(at.(float64))].(string))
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

// replayed is one recorded provider answer.
type replayed struct {
	entry *jsjson.Object
	used  bool
}

// recordedSource answers each call as the TypeScript source provider answered the same call: same operation and
// arguments (keys in any order), in the order the call made them. The clock moves to the time each answer came
// at. A call the TypeScript service did not make fails.
type recordedSource struct {
	t       *testing.T
	mu      sync.Mutex
	entries []*replayed
	clock   *int64
	missed  []string
	// apply changes the store's records as a recorded state shows them: what a test's provider changed while it
	// answered.
	apply func(index any)
}

var _ sourceport.Port = (*recordedSource)(nil)

// enforcementShown and guidanceCounted are what an improvement request's pull request body adds to each point
// line and after the points, in the canonical JSON text of a publication's input.
var (
	enforcementShown = regexp.MustCompile(` · 강제 방식: (?:등록 검사|하네스 검사|지침 문장)\\n`)
	guidanceCounted  = regexp.MustCompile(`\\n지침 문장만으로 고친 개선점: \d+개\\n`)
)

// withoutEnforcement is the canonical input of a call with an improvement request's body as the recorded
// TypeScript body states it. Contract change (projects/evolution, 2026-12-09): the body shows each point's
// enforcement and counts the points only guidance enforces, which the recorded bodies predate; the count is
// there, and the rest of the body is compared as recorded (TestImprovementBody checks the added lines).
func (s *recordedSource) withoutEnforcement(operation, key string) string {
	if operation != "publish" || !strings.Contains(key, "Milo 팩토리 마일로 루프의 개선 요청입니다.") {
		return key
	}
	if !guidanceCounted.MatchString(key) {
		s.t.Errorf("an improvement request's body without its guidance count: %s", key)
	}
	return guidanceCounted.ReplaceAllString(enforcementShown.ReplaceAllString(key, `\n`), `\n`)
}

func (s *recordedSource) answer(ctx context.Context, operation string, input []any, authorize sourceport.Authorize, into any) error {
	s.mu.Lock()
	key := s.withoutEnforcement(operation, canonical(input))
	var found *replayed
	for _, item := range s.entries {
		if !item.used && text(item.entry, "operation") == operation && canonical(at(item.entry, "input")) == key {
			found = item
			break
		}
	}
	if found == nil {
		var recorded []string
		for _, item := range s.entries {
			if text(item.entry, "operation") == operation {
				recorded = append(recorded, fmt.Sprintf("used=%v %s", item.used, canonical(at(item.entry, "input"))))
			}
		}
		s.missed = append(s.missed, fmt.Sprintf("%s %s; recorded: %s", operation, key, strings.Join(recorded, " | ")))
		s.mu.Unlock()
		return errors.New("a source call the TypeScript service did not make")
	}
	found.used = true
	entry := found.entry
	s.mu.Unlock()
	if index, ok := at(entry, "beforeAuthorize").(float64); ok {
		s.apply(index)
	}
	if authorized, ok := at(entry, "authorized").(string); ok && authorize != nil {
		err := authorize(ctx)
		if (authorized == "ok") != (err == nil) {
			s.mu.Lock()
			s.missed = append(s.missed, fmt.Sprintf("%s authorize answered %v, TypeScript %s", operation, err, authorized))
			s.mu.Unlock()
		}
		if err != nil {
			s.setClock(entry)
			return err
		}
	}
	if index, ok := at(entry, "afterAnswer").(float64); ok {
		s.apply(index)
	}
	s.setClock(entry)
	if failure, ok := at(entry, "failure").(string); ok {
		if at(entry, "limit") == true {
			return &sourceport.CommitLimitExceeded{}
		}
		if failure == "thrown" {
			return errors.New("the provider failed")
		}
		return domain.NewError(domain.Code(failure))
	}
	if into == nil {
		return nil
	}
	return json.Unmarshal(jsjson.MustStringify(at(entry, "answer")), into)
}

// setClock moves the clock to the time the entry's answer came at.
func (s *recordedSource) setClock(entry *jsjson.Object) {
	if now, ok := at(entry, "now").(float64); ok {
		s.mu.Lock()
		*s.clock = int64(now)
		s.mu.Unlock()
	}
}

func remoteValue(pull *cstore.RemotePull) any { return jsonObject(pull) }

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
	return object.Set("changes", changeObjects(input.Changes)).Set("title", input.Title).Set("body", input.Body).
		Set("draft", input.Draft)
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

// recordedWaitsOf answers WaitsForTicket as the TypeScript ticket rule answered each request revision.
type recordedWaitsOf struct {
	t       *testing.T
	answers map[string]bool
	missed  []string
}

func (w *recordedWaitsOf) WaitsForTicket(_ context.Context, request *cstore.WorkRequest) (bool, error) {
	key := request.ID + "@" + jsjson.FormatNumber(request.Revision)
	waits, ok := w.answers[key]
	if !ok {
		w.missed = append(w.missed, key)
	}
	return waits, nil
}

// hookCall is one call of a composed hook, as the recording describes it.
type hookCall struct {
	hook string
	args *jsjson.Object
}

// replay is a store of the test's own holding the records a recorded call started from and the project
// credentials, the delivery service over it with the recorded provider, ticket waits and hooks, and a clock
// that stands at the call's time.
type replay struct {
	db       *apitest.Database
	store    *store.Store
	ctx      *platform.Context
	delivery *Delivery
	source   *recordedSource
	waits    *recordedWaitsOf
	now      int64
	hooks    []hookCall
	mu       sync.Mutex
}

func newReplay(t *testing.T, item *jsjson.Object) *replay {
	t.Helper()
	return newEditedReplay(t, item, nil)
}

// newEditedReplay is newReplay with each record the call started from changed by edit first (nil for none).
func newEditedReplay(t *testing.T, item *jsjson.Object, edit func(kind string, record *jsjson.Object)) *replay {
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
	secrets := at(services, "secrets").(*jsjson.Object)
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
	r := &replay{db: db, store: s}
	now, _ := item.Number("now")
	r.now = int64(now)
	r.source = &recordedSource{t: t, clock: &r.now, apply: func(index any) { r.apply(t, index) }}
	for _, entry := range list(item, "source") {
		r.source.entries = append(r.source.entries, &replayed{entry: entry.(*jsjson.Object)})
	}
	r.waits = &recordedWaitsOf{t: t, answers: map[string]bool{}}
	for _, wait := range list(item, "waits") {
		revision, _ := at(wait, "revision").(float64)
		r.waits.answers[text(wait, "request")+"@"+jsjson.FormatNumber(revision)] = at(wait, "waits") == true
	}
	r.ctx = newContext(t, r, r.source)
	r.delivery = r.newDelivery(r.ctx)
	return r
}

// newContext is a context over the replay's store with source as the provider and the replay's clock.
func newContext(t *testing.T, r *replay, source sourceport.Port) *platform.Context {
	t.Helper()
	c, err := platform.NewContext(platform.Dependencies{Store: r.store, Source: source, DecisionBasis: requestshandler.RelevantDecisionBasis,
		Now: func() int64 {
			r.source.mu.Lock()
			defer r.source.mu.Unlock()
			return r.now
		}})
	if err != nil {
		t.Fatal(err)
	}
	return c
}

// newDelivery is the delivery service over c with the replay's ticket waits and hooks that record their calls.
func (r *replay) newDelivery(c *platform.Context) *Delivery {
	d := NewDelivery(c, projectshandler.NewApprovals(c, requestshandler.DecisionScope{Ctx: c}), r.waits)
	record := func(hook string, args *jsjson.Object) {
		r.mu.Lock()
		r.hooks = append(r.hooks, hookCall{hook: hook, args: args})
		r.mu.Unlock()
	}
	d.OnMerged = func(_ context.Context, pull *Pull, first bool) error {
		record("onMerged", jsjson.Obj("pull", pull.Value.ID, "first", first))
		return nil
	}
	d.ReleaseTierLabel = func(_ context.Context, actor *cstore.User, pull *Pull) error {
		record("releaseTierLabel", jsjson.Obj("actor", actor.ID, "pull", pull.Value.ID))
		return nil
	}
	d.OnEnded = func(run *Run) { record("onEnded", jsjson.Obj("run", run.Value.ID)) }
	return d
}

// apply writes the records of a recorded state the store holds at an earlier revision, and those of the kinds
// the delivery service never creates that it lacks, and removes the memberships the state no longer has: what a
// test's provider changed while it answered, such as a revoked role or a paused project.
func (r *replay) apply(t *testing.T, index any) {
	set := state(index)
	current := r.records(t)
	pool := r.db.Pool(1)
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
			} else if kind == "pulls" || kind == "operations" {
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
		t.Error(err)
	}
}

// actor is the recorded call's actor as the store holds it.
func (r *replay) actor(t *testing.T, id string) *cstore.User {
	t.Helper()
	raw, err := r.store.Get(t.Context(), "users", id)
	if err != nil {
		t.Fatal(err)
	}
	user := &cstore.User{ID: id}
	if raw != nil {
		if err := cstore.Decode("users", raw, user); err != nil {
			t.Fatal(err)
		}
	}
	return user
}

func decoded[T any](t *testing.T, value any) T {
	t.Helper()
	var out T
	if err := json.Unmarshal(jsjson.MustStringify(value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// call makes the recorded call on the Go service and answers its result as a JSON value.
func (r *replay) call(t *testing.T, item *jsjson.Object) (any, error) {
	ctx := t.Context()
	args := at(item, "args").(*jsjson.Object)
	actor := func() *cstore.User { return r.actor(t, text(args, "actor")) }
	pull := func(pull *Pull, err error) (any, error) {
		if err != nil || pull == nil {
			return nil, err
		}
		return pull.Object, nil
	}
	d := r.delivery
	project := text(args, "projectId")
	switch text(item, "call") {
	case "publishRun":
		return pull(d.PublishRun(ctx, actor(), project, text(args, "runId")))
	case "settleRun":
		return pull(d.SettleRun(ctx, actor(), project, text(args, "runId")))
	case "publishImprovement":
		return pull(d.PublishImprovement(ctx, actor(), project, text(args, "runId")))
	case "settleImprovement":
		return pull(d.SettleImprovement(ctx, actor(), project, text(args, "runId")))
	case "publishBaseline":
		revision, _ := at(args, "revision").(float64)
		return pull(d.PublishBaseline(ctx, actor(), project, text(args, "baselineId"), revision))
	case "settleBaseline":
		return pull(d.SettleBaseline(ctx, actor(), project, text(args, "baselineId")))
	case "refresh":
		return pull(d.Refresh(ctx, actor(), project, text(args, "pullId")))
	case "settleCommit":
		return pull(d.SettleCommit(ctx, actor(), project, text(args, "operationId")))
	case "integrate":
		input := IntegrateInput{TargetSHA: text(args, "input", "targetSha"), Changes: decoded[[]cstore.FileChange](t, at(args, "input", "changes")),
			Repair: at(args, "input", "repair") == true}
		if round, ok := at(args, "input", "round").(*jsjson.Object); ok {
			input.Round = new(decoded[cstore.RunsClass](t, round))
		}
		return pull(d.Integrate(ctx, actor(), project, text(args, "pullId"), input))
	case "repair":
		input := RepairInput{Changes: decoded[[]cstore.FileChange](t, at(args, "input", "changes"))}
		if round, ok := at(args, "input", "round").(*jsjson.Object); ok {
			input.Round = new(decoded[cstore.RunsClass](t, round))
		}
		return pull(d.Repair(ctx, actor(), project, text(args, "pullId"), input))
	case "settleWrite":
		revision, _ := at(args, "input", "revision").(float64)
		input := SettleWriteInput{Revision: revision, Reason: text(args, "input", "reason"),
			Outcome: cstore.WriteSettlementOutcome(text(args, "input", "outcome"))}
		operation, err := d.SettleWrite(ctx, actor(), project, text(args, "operationId"), input)
		if err != nil {
			return nil, err
		}
		return operation.Object, nil
	case "endsWithBatch":
		receipt := decoded[cstore.Operation](t, at(args, "receipt"))
		return d.EndsWithBatch(ctx, &receipt)
	}
	t.Fatalf("an unknown call %s", text(item, "call"))
	return nil, nil
}

// records are the store's records by kind and id, each as its JSON text.
func (r *replay) records(t *testing.T) map[string]map[string]string {
	t.Helper()
	all := map[string]map[string]string{}
	for _, kind := range serviceKinds {
		raws, err := r.store.List(t.Context(), store.Kind(kind), nil)
		if err != nil {
			t.Fatal(err)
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

// normalized is a record's text with the provider's answers it keeps — a pull request's remote, a receipt's
// result — in sorted key order: the Go server writes them in the generated type's field order, the TypeScript
// one in the order its provider listed them. Every other part keeps its order.
func normalized(kind, body string) string {
	value, err := jsjson.Parse(body)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return body
	}
	object = object.Clone()
	sortedJSON := func(value any) any {
		parsed, _ := jsjson.Parse(canonical(value))
		return parsed
	}
	switch kind {
	case "pulls":
		if remote, ok := object.Get("remote"); ok {
			object.Set("remote", sortedJSON(remote))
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

// ids maps the ids the Go call gave new records to the ids the TypeScript call gave the same records: new pull
// requests by their provider id, other new records in id order.
func newIDs(before map[string]map[string]string, goAfter, tsAfter map[string]map[string]string) map[string]string {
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
		if kind == "pulls" {
			byRemote := map[string]string{}
			for _, id := range tsIDs {
				value, _ := jsjson.Parse(tsAfter[kind][id])
				byRemote[text(value, "remote", "remoteId")] = id
			}
			for _, id := range goIDs {
				value, _ := jsjson.Parse(goAfter[kind][id])
				if ts, ok := byRemote[text(value, "remote", "remoteId")]; ok {
					mapped[id] = ts
				}
			}
			continue
		}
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

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func failureOf(err error) any {
	if err == nil {
		return nil
	}
	if code := codeOf(err); code != "" {
		return string(code)
	}
	return "thrown"
}

// Every call the TypeScript tests made on the delivery service — publications, read-backs of lost publications,
// settlements, integrations, CI repairs, commit read-backs, refreshes and the batch ends — is made again on the Go
// service from the same records, provider answers, ticket waits and clock: it makes the same provider calls (a
// publication with the same title, description and changes, byte for byte), answers the same result or failure,
// writes the same records byte for byte (the provider's own answers aside, see normalized), records the same audit
// entries and calls the same hooks. The test files are those testdata/typescript-delivery-services.json.gz records.
func TestDeliveryServicesAsTypeScript(t *testing.T) {
	cases := list(services, "cases")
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

// agedForSettlement makes the unknown receipt that the recorded call settled as not applied old enough to be
// settled: the TypeScript service settled one at once, which the contract no longer allows (2026-12-24,
// docs/adr/execution/operations/0001-operations.md). Everything else about the call is still compared. Nil for
// any other call.
func agedForSettlement(item *jsjson.Object) func(kind string, record *jsjson.Object) {
	if text(item, "call") != "settleWrite" || at(item, "failure") != nil {
		return nil
	}
	if outcome := text(item, "args", "input", "outcome"); outcome != "" && outcome != "not_applied" {
		return nil
	}
	now, _ := item.Number("now")
	return func(kind string, record *jsjson.Object) {
		if kind != "operations" || text(record, "id") != text(item, "args", "operationId") || text(record, "state") != "unknown" {
			return
		}
		if updated, _ := record.Number("updatedAt"); now-updated < ports.StoppedAdmissionMS {
			record.Set("updatedAt", now-ports.StoppedAdmissionMS)
		}
	}
}

func replayCase(t *testing.T, item *jsjson.Object) {
	// A TypeScript test may store a record the canonical-record contract refuses (a partial fixture value); the
	// Go store's readers refuse it, so such a call says nothing of the service.
	for kind, texts := range state(at(item, "before")) {
		for _, body := range texts {
			if err := cstore.Validate(kind, []byte(body)); err != nil {
				t.Skipf("the TypeScript test stored a %s record outside the contract", kind)
			}
		}
	}
	r := newEditedReplay(t, item, agedForSettlement(item))
	result, err := r.call(t, item)
	if len(r.source.missed) > 0 {
		t.Errorf("provider calls the TypeScript service did not make:\n%s", strings.Join(r.source.missed, "\n"))
	}
	for _, entry := range r.source.entries {
		if !entry.used {
			t.Errorf("a provider call the Go service did not make: %s %s", text(entry.entry, "operation"), canonical(at(entry.entry, "input")))
		}
	}
	if len(r.waits.missed) > 0 {
		t.Errorf("ticket waits the TypeScript service did not read: %v", r.waits.missed)
	}
	if got, want := failureOf(err), at(item, "failure"); !jsjsonEqual(got, want) {
		t.Fatalf("failure %v (%v), want %v", got, err, want)
	}
	ids := compareAfter(t, r, item)
	// A hook that wrote (another feature's, such as tier label processing) left the TypeScript result read after
	// its writes; the records compared are those before it.
	if _, ownRecords := at(item, "audits").([]any); err == nil && ownRecords {
		want := at(item, "result")
		kind := "pulls"
		if text(item, "call") == "settleWrite" {
			kind = "operations"
		}
		var got, expected string
		switch value := result.(type) {
		case *jsjson.Object:
			got, expected = renamed(normalized(kind, asJSON(value)), ids), normalized(kind, asJSON(want))
		default:
			got, expected = asJSON(value), asJSON(want)
		}
		if got != expected {
			t.Errorf("result\n%s\nwant\n%s", got, expected)
		}
	}
}

// compareAfter compares the records, audit entries and hook calls the Go call left with those the TypeScript
// call left, and answers how the ids of the records the Go call created map to the TypeScript ones.
func compareAfter(t *testing.T, r *replay, item *jsjson.Object) map[string]string {
	t.Helper()
	before := recordedSet(state(at(item, "before")))
	goAfter := r.records(t)
	tsAfter := recordedSet(state(at(item, "after")))
	ids := newIDs(before, goAfter, tsAfter)
	for _, kind := range serviceKinds {
		var keys []string
		for id := range goAfter[kind] {
			keys = append(keys, id)
		}
		for id := range tsAfter[kind] {
			if _, ok := goAfter[kind][id]; !ok && !slices.Contains(mappedValues(ids), id) {
				t.Errorf("%s %s: written by TypeScript, not by Go", kind, id)
			}
		}
		for _, id := range keys {
			want, ok := tsAfter[kind][renamed(id, ids)]
			if !ok {
				t.Errorf("%s %s: written by Go, not by TypeScript:\n%s", kind, id, goAfter[kind][id])
				continue
			}
			if got, want := renamed(normalized(kind, goAfter[kind][id]), ids), recordedNormalized(kind, want); got != want {
				t.Errorf("%s %s:\n%s\nwant\n%s", kind, id, got, want)
			}
		}
	}
	if audits, ok := at(item, "audits").([]any); ok {
		var got []any
		projects := map[string]bool{}
		for kind, records := range goAfter {
			if kind != "projects" {
				continue
			}
			for id := range records {
				projects[id] = true
			}
		}
		var order []string
		for _, audit := range audits {
			if id := text(audit, "projectId"); !slices.Contains(order, id) {
				order = append(order, id)
			}
		}
		for id := range projects {
			if !slices.Contains(order, id) {
				order = append(order, id)
			}
		}
		for _, project := range order {
			entries, err := r.store.History(t.Context(), project, 0, store.PageSize)
			if err != nil {
				t.Fatal(err)
			}
			for _, entry := range entries {
				got = append(got, jsjson.Obj("projectId", project, "actorId", entry.ActorID, "action", entry.Action,
					"targetId", renamed(entry.TargetID, ids), "at", entry.At))
			}
		}
		// What a test's provider changed while it answered was audited as that change, which the Go test makes
		// without its audit entry.
		if injected(item) {
			var own []any
			for _, audit := range audits {
				if slices.Contains(deliveryActions, text(audit, "action")) {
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
	for _, call := range r.hooks {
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
	if want := list(item, "hooks"); canonical(hooks) != canonical(want) && !(len(hooks) == 0 && len(want) == 0) {
		t.Errorf("hooks %s\nwant %s", canonical(hooks), canonical(want))
	}
	return ids
}

func mappedValues(ids map[string]string) []string {
	var values []string
	for _, value := range ids {
		values = append(values, value)
	}
	return values
}

func jsjsonEqual(a, b any) bool { return asJSON(a) == asJSON(b) }

// deliveryActions are the audit actions the delivery service records.
var deliveryActions = []string{"external.admitted", "publication.recorded", "external.settled_not_applied",
	"external.settled_rewritten", "external.settled_unidentified", "baseline.publication_recorded", "pull.integrated",
	"pull.ci_repaired"}

// injected reports whether a test's provider changed records while it answered the recorded call.
func injected(item *jsjson.Object) bool {
	return slices.ContainsFunc(list(item, "source"), func(entry any) bool {
		return at(entry, "beforeAuthorize") != nil || at(entry, "afterAnswer") != nil
	})
}
