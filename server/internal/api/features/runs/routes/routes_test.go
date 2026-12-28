package runsroutes_test

import (
	"context"
	"encoding/json"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/storetest"
)

// seeded is the Go application over the records, tokens and secrets the recorded request c started from, with
// long work deferred when longWork is set.
func seeded(t *testing.T, f *routereplay.Fixture, c routereplay.Case, longWork bool) *routereplay.World {
	t.Helper()
	db := apitest.NewDatabase(t)
	s := db.Store()
	ctx := t.Context()
	state := storetest.State{}
	for kind, items := range f.States[c.Before] {
		for _, item := range items {
			object := routereplay.Object(t, []byte(f.Records[item]))
			id, _ := object.String("id")
			project, _ := object.String("projectId")
			revision, _ := object.Number("revision")
			state.Documents = append(state.Documents, storetest.Document{Kind: kind, ID: id, ProjectID: project, Revision: int64(revision),
				Body: f.Records[item]})
		}
	}
	for _, token := range c.Tokens {
		var expires *int64
		if token.ExpiresAt != nil {
			at := int64(*token.ExpiresAt)
			expires = &at
		}
		state.Tokens = append(state.Tokens, storetest.Token{Hash: token.Hash, UserID: token.UserID, ExpiresAt: expires})
	}
	db.Seed(state)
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
	c.Options.LongWork = longWork
	return routereplay.Start(t, c, s)
}

// recordedCase is the first recorded request of the route in a test whose name holds test and whose answer has
// the status.
func recordedCase(t *testing.T, f *routereplay.Fixture, route, test string, status int) routereplay.Case {
	t.Helper()
	for _, c := range f.Cases {
		if c.Route == route && strings.Contains(c.Test, test) && c.Response.Status == status {
			return c
		}
	}
	t.Fatalf("no recorded %s %d in %q", route, status, test)
	return routereplay.Case{}
}

type answer struct {
	httpapp.Result
}

func (a answer) object(t *testing.T) *jsjson.Object {
	t.Helper()
	value, err := jsjson.ParseBytes(a.Body)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		t.Fatalf("body %s", a.Body)
	}
	return object
}

func (a answer) code() string {
	var failure struct {
		Error struct {
			Code string `json:"code"`
		} `json:"error"`
	}
	_ = json.Unmarshal(a.Body, &failure)
	return failure.Error.Code
}

func send(w *routereplay.World, path, method string, payload any, token string) answer {
	return answer{w.App.Serve(context.Background(), routetest.Request(path, method, payload, token))}
}

// business-feedback-loop.test.ts: "lets a designated domain expert adopt through the deferred adoption job and
// denies others without recording intent" — the HTTP part: others are refused before any intent is recorded;
// the designated expert's request is deferred with a queued job recorded as its own, the same request asked
// again answers that job, and a stale revision is refused. (Running the job is the worker's.)
func TestDesignatedDomainExpertAdoptsThroughTheDeferredAdoptionJob(t *testing.T) {
	f := routereplay.Load(t)
	c := recordedCase(t, f, "POST /api/projects/:projectId/ontologies/:id/adopt",
		"lets a designated domain expert adopt through the deferred adoption job", 200)
	w := seeded(t, f, c, true)
	path := strings.TrimPrefix(c.Request.URL, "/api")
	token := strings.TrimPrefix(c.Request.Headers["authorization"], "Bearer ")
	parts := strings.Split(path, "/")
	projectID, ontologyID := parts[2], parts[4]
	ctx := context.Background()
	jobs := func() []json.RawMessage {
		raws, err := w.Store.List(ctx, "controlJobs", &projectID)
		if err != nil {
			t.Fatal(err)
		}
		return raws
	}
	ontology, err := w.Store.Require(ctx, "ontologies", ontologyID)
	if err != nil {
		t.Fatal(err)
	}
	var candidate struct {
		Revision float64 `json:"revision"`
	}
	_ = json.Unmarshal(ontology, &candidate)

	// A reader of the project is no owner of its meaning.
	viewer := "test-business-reader-token"
	if refused := send(w, path, "POST", jsjson.Obj("revision", candidate.Revision), viewer); refused.Status != 403 || refused.code() != "forbidden" {
		t.Fatalf("a viewer's adoption answered %d %s", refused.Status, refused.Body)
	}
	if stale := send(w, path, "POST", jsjson.Obj("revision", candidate.Revision+1), token); stale.Status != 409 || stale.code() != "conflict" {
		t.Fatalf("a stale revision answered %d %s", stale.Status, stale.Body)
	}
	if invalid := send(w, path, "POST", jsjson.Obj("revision", candidate.Revision, "extra", true), token); invalid.Status != 400 || invalid.code() != "invalid_input" {
		t.Fatalf("an unknown key answered %d %s", invalid.Status, invalid.Body)
	}
	if len(jobs()) != 0 {
		t.Fatalf("refused adoptions recorded intent: %s", jobs())
	}
	first := send(w, path, "POST", jsjson.Obj("revision", candidate.Revision), token)
	if first.Status != 200 {
		t.Fatalf("deferred adoption answered %d %s", first.Status, first.Body)
	}
	deferred := first.object(t)
	jobID, _ := deferred.String("jobId")
	if keys := deferred.Keys(); len(keys) != 2 || keys[0] != "deferred" || keys[1] != "jobId" || jobID == "" {
		t.Fatalf("deferral %s", first.Body)
	}
	again := send(w, path, "POST", jsjson.Obj("revision", candidate.Revision), token)
	if again.Status != 200 || string(again.Body) != string(first.Body) {
		t.Fatalf("the same adoption asked again answered %d %s, want %s", again.Status, again.Body, first.Body)
	}
	recorded := jobs()
	if len(recorded) != 1 {
		t.Fatalf("%d jobs, want one", len(recorded))
	}
	job := routereplay.Object(t, recorded[0])
	want := []string{"id", "projectId", "revision", "createdAt", "updatedAt", "action", "targetId", "expectedRevision",
		"exampleIds", "actorId", "state", "result", "error", "startedAt", "completedAt"}
	if strings.Join(job.Keys(), ",") != strings.Join(want, ",") {
		t.Fatalf("job keys %v, want %v", job.Keys(), want)
	}
	for key, value := range map[string]any{"id": jobID, "projectId": projectID, "action": "ontology_adopt", "targetId": ontologyID,
		"expectedRevision": candidate.Revision, "state": "queued", "result": nil, "error": nil, "startedAt": nil,
		"completedAt": nil, "revision": float64(1)} {
		if got, _ := job.Get(key); got != value {
			t.Errorf("job %s = %v, want %v", key, got, value)
		}
	}
	if examples, _ := job.Get("exampleIds"); len(examples.([]any)) != 0 {
		t.Errorf("job exampleIds = %v", examples)
	}
	entries, err := w.Store.History(ctx, projectID, 0, 100)
	if err != nil {
		t.Fatal(err)
	}
	queued := 0
	for _, entry := range entries {
		if entry.Action == "control_job.queued" && entry.TargetID == ontologyID {
			queued++
		}
	}
	if queued != 2 {
		t.Errorf("%d control_job.queued audit entries, want one per accepted request (2)", queued)
	}
	if after, _ := w.Store.Require(ctx, "ontologies", ontologyID); string(after) != string(ontology) {
		t.Errorf("deferral changed the candidate:\n%s\n%s", after, ontology)
	}
}

// project-isolation-routes.test.ts (deferred=true): a deferred publication of a run is still refused before any
// intent is recorded when the run belongs to another project, and the deferral answers only for the run's own
// project.
func TestDeferredRunPublicationChecksTheRunFirst(t *testing.T) {
	fx := routetest.New(t, routetest.Options{LongWork: true})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	fx.Call("/projects/"+projectID+"/runs/missing/publish", "POST", nil, "").Expect(404, "not_found")
	other := fx.CreateProject("Other project", "team/other")
	otherID, _ := other.String("id")
	run := fx.Call("/projects/"+otherID+"/runs", "POST", jsjson.Obj("kind", "baseline"), "")
	if run.Status != 200 {
		t.Fatalf("baseline run %d %s", run.Status, run.Body)
	}
	runID, _ := run.Object().String("id")
	fx.Call("/projects/"+projectID+"/runs/"+runID+"/publish", "POST", nil, "").Expect(404, "not_found")
	if jobs, _ := fx.Store.List(context.Background(), "controlJobs", nil); len(jobs) != 0 {
		t.Fatalf("a refused publication recorded intent: %s", jobs)
	}
	deferred := fx.Call("/projects/"+otherID+"/runs/"+runID+"/publish", "POST", nil, "").Expect(200, "").Object()
	if value, _ := deferred.Get("deferred"); value != true {
		t.Fatalf("publication answered %v", deferred)
	}
}

// The runs route reads its body before the actor, as the TypeScript route parses the input first: an invalid
// body is invalid_input even without a credential, a valid one unauthenticated.
func TestRunsReadTheirInputBeforeTheActor(t *testing.T) {
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	path := "/projects/" + projectID + "/runs"
	fx.Call(path, "POST", jsjson.Obj("kind", "deploy"), "nobody").Expect(400, "invalid_input")
	fx.Call(path, "POST", jsjson.Obj("kind", "baseline", "requestId", nil, "extra", 1), "nobody").Expect(400, "invalid_input")
	fx.Call(path, "POST", jsjson.Obj("kind", "baseline"), "nobody").Expect(401, "unauthenticated")
	// requestId defaults to null.
	run := fx.Call(path, "POST", jsjson.Obj("kind", "baseline"), "").Expect(200, "").Object()
	if requestID, ok := run.Get("requestId"); !ok || requestID != nil {
		t.Fatalf("run requestId = %v", requestID)
	}
}

// Settlement reasons and feedback bodies are counted in code points, as zod counts them, and trimmed reasons
// must still say something.
func TestSettlementAndFeedbackLimitsCountCodePoints(t *testing.T) {
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	emoji := "\U0001F600"
	for _, path := range []string{"/projects/" + projectID + "/runs/missing/settle", "/projects/" + projectID + "/operations/missing/settle"} {
		fx.Call(path, "POST", jsjson.Obj("revision", 1, "reason", strings.Repeat(emoji, 2000)), "").Expect(404, "not_found")
		fx.Call(path, "POST", jsjson.Obj("revision", 1, "reason", " "+strings.Repeat(emoji, 2000)+" "), "").Expect(404, "not_found")
		fx.Call(path, "POST", jsjson.Obj("revision", 1, "reason", strings.Repeat(emoji, 2001)), "").Expect(400, "invalid_input")
		fx.Call(path, "POST", jsjson.Obj("revision", 1, "reason", " \t "), "").Expect(400, "invalid_input")
		fx.Call(path, "POST", jsjson.Obj("revision", 0, "reason", "checked"), "").Expect(400, "invalid_input")
		fx.Call(path, "POST", jsjson.Obj("revision", 1.5, "reason", "checked"), "").Expect(400, "invalid_input")
		fx.Call(path, "POST", jsjson.Obj("revision", 9007199254740992.0, "reason", "checked"), "").Expect(400, "invalid_input")
	}
	operations := "/projects/" + projectID + "/operations/missing/settle"
	fx.Call(operations, "POST", jsjson.Obj("revision", 1, "reason", "checked", "outcome", "rewritten"), "").Expect(404, "not_found")
	fx.Call(operations, "POST", jsjson.Obj("revision", 1, "reason", "checked", "outcome", "ended_with_batch"), "").Expect(400, "invalid_input")
	runs := "/projects/" + projectID + "/runs/missing/settle"
	fx.Call(runs, "POST", jsjson.Obj("revision", 1, "reason", "checked", "outcome", "not_applied"), "").Expect(400, "invalid_input")

	feedback := "/projects/" + projectID + "/feedback"
	fx.Call(feedback, "POST", jsjson.Obj("targetType", "run", "targetId", "missing", "body", strings.Repeat(emoji, 100000)), "").Expect(404, "not_found")
	fx.Call(feedback, "POST", jsjson.Obj("targetType", "run", "targetId", "missing", "body", strings.Repeat(emoji, 100001)), "").Expect(400, "invalid_input")
	fx.Call(feedback, "POST", jsjson.Obj("targetType", "run", "targetId", "missing", "body", ""), "").Expect(400, "invalid_input")
	fx.Call(feedback, "POST", jsjson.Obj("targetType", "ticket", "targetId", "missing", "body", "x"), "").Expect(400, "invalid_input")
	fx.Call(feedback, "POST", routetest.Text("{"), "").Expect(400, "invalid_input")
}

// person-text-secrets.test.ts: "answers a retried request whose text holds a project secret with the request
// already recorded" — over HTTP without a secret: the same request under the same idempotency key answers the
// recorded one, a different one under it is a conflict, and a key over 200 UTF-16 code units is invalid.
func TestRetriedRequestUnderItsIdempotencyKeyAnswersTheRecordedOne(t *testing.T) {
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	send := func(payload *jsjson.Object, key string) routetest.Response {
		request := routetest.Request("/projects/"+projectID+"/requests", "POST", payload, routetest.AdminToken)
		request.Header["idempotency-key"] = key
		return fx.Serve(request)
	}
	plain := jsjson.Obj("title", "Refunds", "body", "Allow late refunds.")
	first := send(plain, "retry-plain").Expect(200, "")
	before, _ := fx.Store.List(context.Background(), "requests", &projectID)
	retried := send(plain, "retry-plain").Expect(200, "")
	if string(retried.Body) != string(first.Body) {
		t.Fatalf("retry answered %s, want %s", retried.Body, first.Body)
	}
	send(jsjson.Obj("title", "Other refunds", "body", "Allow late refunds."), "retry-plain").Expect(409, "conflict")
	after, _ := fx.Store.List(context.Background(), "requests", &projectID)
	if len(after) != len(before) {
		t.Fatalf("%d requests after the retries, want %d", len(after), len(before))
	}
	// 200 two-unit characters are 400 UTF-16 code units.
	send(plain, strings.Repeat("\U0001F600", 101)).Expect(400, "invalid_input")
	send(plain, strings.Repeat("k", 200)).Expect(200, "")
	key := first.Object()
	if source, _ := key.Object("source"); source == nil {
		t.Fatalf("request %s has no source", first.Body)
	}
}

// project-access.test.ts: a viewer reads the work views but cannot start, cancel or settle work, and a refused
// write changes nothing.
func TestViewersReadWorkViewsButChangeNothing(t *testing.T) {
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	viewer := fx.AddUser("viewer")
	fx.Call("/projects/"+projectID+"/members/"+viewer.ID, "PUT", jsjson.Obj("role", "viewer"), "").Expect(200, "")
	token := "test-viewer-token"
	for _, path := range []string{"/dashboard", "/dashboard/state", "/patterns", "/pattern-periods"} {
		fx.Call("/projects/"+projectID+path, "GET", nil, token).Expect(200, "")
	}
	before := fx.Everything()
	fx.Call("/projects/"+projectID+"/runs", "POST", jsjson.Obj("kind", "baseline"), token).Expect(403, "forbidden")
	fx.Call("/projects/"+projectID+"/requests", "POST", jsjson.Obj("title", "x", "body", "y"), token).Expect(403, "forbidden")
	fx.Call("/projects/"+projectID+"/feedback", "POST", jsjson.Obj("targetType", "run", "targetId", "x", "body", "y"), token).Expect(403, "forbidden")
	if after := fx.Everything(); after != before {
		t.Fatal("refused writes changed the store")
	}
	// Someone who is no member reads nothing.
	fx.AddUser("stranger")
	fx.Call("/projects/"+projectID+"/dashboard", "GET", nil, "test-stranger-token").Expect(403, "forbidden")
	fx.Call("/projects/"+projectID+"/runs/x/screens", "GET", nil, "test-stranger-token").Expect(403, "forbidden")
}

// An improvement batch belongs to no request, so it is not published as a request's change: the answer is a
// refusal that changes nothing.
func TestAnImprovementBatchIsNotPublishedAsARequestsChange(t *testing.T) {
	f := routereplay.Load(t)
	c := recordedCase(t, f, "POST /api/projects/:projectId/runs/:id/publish", "", 200)
	parts := strings.Split(c.Request.URL, "/")
	projectID, runID := parts[3], parts[5]
	w := seeded(t, f, c, false)
	stored, err := w.Store.Require(t.Context(), "runs", runID)
	if err != nil {
		t.Fatal(err)
	}
	run := routereplay.Object(t, stored)
	revision, _ := run.Number("revision")
	if err := w.Store.Atomic(t.Context(), func(ctx context.Context) error {
		_, err := w.Store.Put(ctx, "runs", jsjson.MustStringify(run.Clone().Set("requestId", nil)), int64(revision))
		return err
	}); err != nil {
		t.Fatal(err)
	}
	refused := send(w, strings.TrimPrefix(c.Request.URL, "/api"), "POST", nil, routetest.AdminToken)
	if refused.Status != 404 || refused.code() != "not_found" {
		t.Errorf("publication answered %d %s", refused.Status, refused.Body)
	}
	if operations, _ := w.Store.List(t.Context(), "operations", &projectID); len(operations) != len(f.States[c.Before]["operations"]) {
		t.Errorf("the refused publication left a receipt: %s", operations)
	}
}

// A pattern review started without a body starts as one with an empty object does; anything else is refused.
func TestAPatternReviewStartsWithoutABody(t *testing.T) {
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	path := "/projects/" + projectID + "/patterns"
	fx.Call(path, "POST", jsjson.Obj("since", 1), "").Expect(400, "invalid_input")
	started := fx.Call(path, "POST", nil, "").Expect(200, "").Object()
	if owner, _ := started.String("projectId"); owner != projectID {
		t.Errorf("answered %v", started)
	}
}
