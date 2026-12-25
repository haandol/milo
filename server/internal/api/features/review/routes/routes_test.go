package reviewroutes_test

import (
	"slices"
	"testing"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store/storetest"
)

func unauthenticated(path string, payload any) *httpapp.Request {
	request := routetest.Request(path, "POST", payload, "")
	delete(request.Header, "authorization")
	return request
}

// review-mode-switch.test.ts: the review mode is one of manual, display and apply at a revision, read before the
// actor is: a body the schema refuses is invalid_input even without a credential, and changes nothing.
func TestReviewModeInputIsCheckedBeforeTheActor(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	project := f.CreateProject("Test project", "team/repository")
	id, _ := project.String("id")
	path := "/projects/" + id + "/review-mode"
	before := f.Everything()
	for _, body := range []any{
		jsjson.Obj("revision", 1, "mode", "auto"),
		jsjson.Obj("revision", 0, "mode", "apply"),
		jsjson.Obj("revision", 1.5, "mode", "apply"),
		jsjson.Obj("revision", 1, "mode", "apply", "extra", true),
		jsjson.Obj("mode", "apply"),
		routetest.Text("{"),
		[]any{},
	} {
		f.Serve(unauthenticated(path, body)).Expect(400, "invalid_input")
		f.Call(path, "POST", body, "").Expect(400, "invalid_input")
	}
	f.Serve(unauthenticated(path, jsjson.Obj("revision", 1, "mode", "display"))).Expect(401, "unauthenticated")
	if f.Everything() != before {
		t.Fatal("a refused review mode change wrote")
	}
	// A person who is no member is refused.
	f.AddUser("stranger")
	revision, _ := f.Record("projects", id).Number("revision")
	f.Call(path, "POST", jsjson.Obj("revision", revision, "mode", "display"), "test-stranger-token").Expect(403, "forbidden")
}

// review-rubric-validation.test.ts: a validation names at least one example and the rubric revision it reviewed.
func TestValidationNeedsExamplesAndARevision(t *testing.T) {
	for _, longWork := range []bool{false, true} {
		f := routetest.New(t, routetest.Options{LongWork: longWork})
		project := f.CreateProject("Test project", "team/repository")
		id, _ := project.String("id")
		path := "/projects/" + id + "/policies/policy/validate"
		before := f.Everything()
		for _, body := range []any{
			jsjson.Obj("revision", 1, "exampleIds", []any{}),
			jsjson.Obj("revision", 1, "exampleIds", []any{1}),
			jsjson.Obj("revision", 1, "exampleIds", "a"),
			jsjson.Obj("exampleIds", []any{"a"}),
			jsjson.Obj("revision", 1, "exampleIds", []any{"a"}, "step", nil),
		} {
			f.Serve(unauthenticated(path, body)).Expect(400, "invalid_input")
		}
		f.Serve(unauthenticated(path, jsjson.Obj("revision", 1, "exampleIds", []any{"a"}))).Expect(401, "unauthenticated")
		f.Call(path, "POST", jsjson.Obj("revision", 1, "exampleIds", []any{"a"}), "").Expect(404, "not_found")
		if f.Everything() != before {
			t.Fatal("a refused validation wrote")
		}
	}
}

// console-jobs.test.ts and control-jobs.test.ts: with long work deferred, a pull request's classification is a
// control job recorded after the contributor check; a person who is no member records nothing, and asking again
// answers the job already queued.
func TestClassificationIsDeferredAfterTheContributorCheck(t *testing.T) {
	c := recorded(t, "POST /api/projects/:projectId/pulls/:id/classify", 200)
	f := seeded(t, c, routetest.Options{LongWork: true})
	f.AddUser("stranger")
	before := f.Everything()
	f.Call(pathOf(c), "POST", nil, "test-stranger-token").Expect(403, "forbidden")
	if f.Everything() != before {
		t.Fatal("a refused classification recorded intent")
	}
	first := f.Call(pathOf(c), "POST", nil, bearer(c)).Expect(200, "").Object()
	if deferred, _ := first.Get("deferred"); deferred != true || first.Len() != 2 {
		t.Fatalf("answer %s", jsjson.MustStringify(first))
	}
	jobID, _ := first.String("jobId")
	job := f.Record("controlJobs", jobID)
	want := []string{"id", "projectId", "revision", "createdAt", "updatedAt", "action", "targetId", "expectedRevision",
		"exampleIds", "actorId", "state", "result", "error", "startedAt", "completedAt"}
	if keys := job.Keys(); len(keys) != len(want) {
		t.Fatalf("job keys %v", keys)
	} else {
		for i := range want {
			if keys[i] != want[i] {
				t.Fatalf("job keys %v, want %v", keys, want)
			}
		}
	}
	if action, _ := job.String("action"); action != "pull_classify" {
		t.Fatalf("job %s", jsjson.MustStringify(job))
	}
	if expected, _ := job.Get("expectedRevision"); expected != nil {
		t.Fatalf("job %s", jsjson.MustStringify(job))
	}
	again := f.Call(pathOf(c), "POST", nil, bearer(c)).Expect(200, "").Object()
	if id, _ := again.String("jobId"); id != jobID {
		t.Fatalf("second job %s, want %s", id, jobID)
	}
	if jobs := list(t, f, "controlJobs"); len(jobs) != 1 {
		t.Fatalf("%d jobs", len(jobs))
	}
}

// console-jobs.test.ts: a deferred merge is recorded only for an administrator of the project; the deferral is
// checked before the actor is authenticated, so an unknown pull request of a person without a credential is
// unauthenticated.
func TestMergeIsDeferredForAdministratorsOnly(t *testing.T) {
	c := recorded(t, "POST /api/projects/:projectId/pulls/:id/merge", 409)
	f := seeded(t, c, routetest.Options{LongWork: true})
	f.AddUser("stranger")
	before := f.Everything()
	f.Call(pathOf(c), "POST", nil, "test-stranger-token").Expect(403, "forbidden")
	f.Serve(unauthenticated(pathOf(c), nil)).Expect(401, "unauthenticated")
	if f.Everything() != before {
		t.Fatal("a refused merge recorded intent")
	}
	answer := f.Call(pathOf(c), "POST", nil, bearer(c)).Expect(200, "").Object()
	jobID, _ := answer.String("jobId")
	if action, _ := f.Record("controlJobs", jobID).String("action"); action != "pull_merge" {
		t.Fatalf("job %s", jsjson.MustStringify(f.Record("controlJobs", jobID)))
	}
}

// review-rubric-under-tier.test.ts and console-jobs.test.ts: a deferred validation is recorded at the rubric
// revision reviewed with its examples; another revision is a conflict that records nothing.
func TestValidationIsDeferredAtTheReviewedRevision(t *testing.T) {
	c := recorded(t, "POST /api/projects/:projectId/policies/:id/validate", 409)
	f := seeded(t, c, routetest.Options{LongWork: true})
	input := routetestObject(t, *c.Request.Payload)
	policyID := lastSegment(pathOf(c), 1)
	revision, _ := f.Record("policies", policyID).Number("revision")
	examples, _ := input.Get("exampleIds")
	before := f.Everything()
	f.Call(pathOf(c), "POST", jsjson.Obj("revision", revision+1, "exampleIds", examples), bearer(c)).Expect(409, "conflict")
	if f.Everything() != before {
		t.Fatal("a conflicting validation recorded intent")
	}
	answer := f.Call(pathOf(c), "POST", jsjson.Obj("revision", revision, "exampleIds", examples), bearer(c)).Expect(200, "").Object()
	jobID, _ := answer.String("jobId")
	job := f.Record("controlJobs", jobID)
	if expected, _ := job.Number("expectedRevision"); expected != revision {
		t.Fatalf("job %s", jsjson.MustStringify(job))
	}
	if got, _ := job.Get("exampleIds"); string(jsjson.MustStringify(got)) != string(jsjson.MustStringify(examples)) {
		t.Fatalf("job examples %s, want %s", jsjson.MustStringify(got), jsjson.MustStringify(examples))
	}
}

func routetestObject(t *testing.T, text string) *jsjson.Object {
	t.Helper()
	value, err := jsjson.Parse(text)
	if err != nil {
		t.Fatal(err)
	}
	return value.(*jsjson.Object)
}

// lastSegment is the path segment back segments before the last one.
func lastSegment(path string, back int) string {
	segments := []string{}
	start := 0
	for i := 0; i <= len(path); i++ {
		if i == len(path) || path[i] == '/' {
			segments = append(segments, path[start:i])
			start = i + 1
		}
	}
	return segments[len(segments)-1-back]
}

// project-isolation-routes.test.ts "never changes or reveals project B through project A paths": an
// administrator of project A who names project B's pull requests and rubric revisions through A's path is
// answered without them, the calls that would change B's own state are not found, and B's records stay as they
// were; through B's own path its administrator finds those objects, so the refusal is the project boundary's.
func TestProjectPathsNeverReachAnotherProjectsObjects(t *testing.T) {
	c := recorded(t, "POST /api/projects/:projectId/policies/:id/validate", 409)
	f := seeded(t, c, routetest.Options{})
	b := lastSegment(pathOf(c), 3)
	policyID := lastSegment(pathOf(c), 1)
	policy := f.Record("policies", policyID)
	policyRevision, _ := policy.Number("revision")
	input := routetestObject(t, *c.Request.Payload)
	examples, _ := input.Get("exampleIds")
	var pullID string
	for _, pull := range list(t, f, "pulls") {
		if project, _ := pull.String("projectId"); project == b {
			pullID, _ = pull.String("id")
			break
		}
	}
	if pullID == "" {
		t.Fatal("the recorded project has no pull request")
	}
	a, _ := f.CreateProject("A", "team/a").String("id")
	f.AddUser("alice")
	f.Call("/projects/"+a+"/members/alice", "PUT", jsjson.Obj("role", "admin"), "").Expect(200, "")
	rows := func() string {
		state := f.DB.State()
		audit := slices.DeleteFunc(state.Audit, func(entry storetest.Audit) bool { return entry.ProjectID != b })
		return storetest.Text(storetest.In(state.Documents, b)) + storetest.Text(audit)
	}
	before := rows()
	A := "/projects/" + a
	scoped := [][3]any{
		{"POST", A + "/pulls/" + pullID + "/counterexamples", jsjson.Obj("kind", "objection", "tier", "medium", "explanation", "cross")},
		{"POST", A + "/policies/" + policyID + "/archive", jsjson.Obj("revision", policyRevision)},
	}
	calls := append([][3]any{
		{"POST", A + "/pulls/" + pullID + "/refresh", jsjson.Obj()},
		{"POST", A + "/pulls/" + pullID + "/classify", jsjson.Obj()},
		{"POST", A + "/pulls/" + pullID + "/merge", jsjson.Obj()},
		{"POST", A + "/pulls/" + pullID + "/tier-floor", jsjson.Obj("tier", "high", "reason", "cross")},
		{"DELETE", A + "/pulls/" + pullID + "/tier-floor", nil},
		{"POST", A + "/policies/" + policyID + "/validate", jsjson.Obj("revision", policyRevision, "exampleIds", examples)},
		{"POST", A + "/policies/" + policyID + "/activate", jsjson.Obj("revision", policyRevision)},
		{"POST", A + "/policies/" + policyID + "/pause", jsjson.Obj("revision", policyRevision)},
	}, scoped...)
	for _, call := range calls {
		response := f.Call(call[1].(string), call[0].(string), call[2], "test-alice-token")
		if response.Status < 400 {
			t.Errorf("%s %s answered %d %s", call[0], call[1], response.Status, response.Body)
		}
		if response.Status >= 500 {
			t.Errorf("%s %s answered %d %s", call[0], call[1], response.Status, response.Body)
		}
	}
	for _, call := range scoped {
		f.Call(call[1].(string), call[0].(string), call[2], "test-alice-token").Expect(404, "not_found")
	}
	if rows() != before {
		t.Fatal("a call through project A's path changed project B")
	}
	for _, call := range scoped {
		path := "/projects/" + b + call[1].(string)[len(A):]
		if own := f.Call(path, call[0].(string), call[2], ""); own.Status == 404 || own.Status >= 500 {
			t.Errorf("%s %s through B's path answered %d %s", call[0], path, own.Status, own.Body)
		}
	}
}
