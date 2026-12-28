package projectsroutes_test

import (
	"context"
	"fmt"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The HTTP answers of the projects routes the recorded requests do not reach: the TypeScript routes' schema rules
// (what each route reads before the actor, lengths in code points, the coerced audit cursor, the page size) and the
// answers built from records no recorded test held.

// The route schemas read path parameters and bodies before the actor, as zod parses them first.
func TestReadsItsInputBeforeTheActor(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	p := f.CreateProject("Test project", "team/repository")
	id := text(t, p, "id")
	for _, request := range []struct {
		name, method, path string
		payload            any
	}{
		{"a kind no project read shows", "GET", "/projects/" + id + "/collections/users", nil},
		{"a revision of a kind no project read shows", "GET", "/projects/" + id + "/revisions/memberships/x", nil},
		{"a reviewer without its identity", "PUT", "/projects/" + id + "/reviewers/admin", jsjson.Obj("commitEmails", []any{})},
		{"a member without its role", "PUT", "/projects/" + id + "/members/admin", jsjson.NewObject()},
		{"a profile without its fields", "POST", "/projects/" + id + "/profiles", jsjson.Obj("revision", 1)},
	} {
		if response := f.Call(request.path, request.method, request.payload, "not-a-token"); response.Status != 400 ||
			response.ErrorCode() != "invalid_input" {
			t.Errorf("%s: %d %s", request.name, response.Status, response.Body)
		}
	}
	// A body the route reads after the actor is answered as unauthenticated first.
	f.Call("/projects/"+id+"/profiles/x/activate", "POST", jsjson.Obj("revision", "1"), "not-a-token").Expect(401, "unauthenticated")
	f.Call("/projects/"+id+"/factory-draft", "PUT", routetest.Text("{"), "not-a-token").Expect(401, "unauthenticated")
}

// zod counts a string's length in code points: a character outside the Basic Multilingual Plane is one.
func TestCountsStringLengthsInCodePoints(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	p := f.CreateProject("Test project", "team/repository")
	id := text(t, p, "id")
	identity := strings.Repeat("😀", 2048)
	f.Call("/projects/"+id+"/reviewers/admin", "PUT", jsjson.Obj("identity", identity+"😀"), "").Expect(400, "invalid_input")
	if len(f.Source.Verified) != 0 {
		t.Fatal("a refused identity reached the provider")
	}
	// Surrounding whitespace is trimmed before the length is counted.
	f.Call("/projects/"+id+"/reviewers/admin", "PUT", jsjson.Obj("identity", "  "+identity+"\n"), "").Expect(200, "")
	if len(f.Source.Verified) != 1 || f.Source.Verified[0] != identity {
		t.Fatalf("verified %d identities", len(f.Source.Verified))
	}
	f.Call("/projects/"+id+"/reviewers/admin", "PUT", jsjson.Obj("identity", " \t "), "").Expect(400, "invalid_input")
	emails := make([]any, 11)
	for i := range emails {
		emails[i] = fmt.Sprintf("person%d@example.com", i)
	}
	f.Call("/projects/"+id+"/reviewers/admin", "PUT", jsjson.Obj("identity", nil, "commitEmails", emails), "").Expect(400, "invalid_input")
	f.Call("/projects/"+id+"/reviewers/admin", "PUT", jsjson.Obj("identity", nil, "commitEmails", []any{"a..b@example.com"}), "").
		Expect(400, "invalid_input")
}

func TestReadsTheAuditCursorAsJavaScriptsNumberDoes(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	count := func(query string) int {
		items, _ := f.Call("/projects/"+id+"/audit"+query, "GET", nil, "").Expect(200, "").Object().Get("items")
		return len(items.([]any))
	}
	all := count("")
	if all == 0 {
		t.Fatal("the project's creation is audited")
	}
	for query, want := range map[string]int{"?after=": all, "?after=%200%20": all, "?after=0x0": all, "?after=1e400": -1,
		"?after=-1": -1, "?after=1.5": -1, "?after=x": -1, "?after=1&after=2": -1, "?other=1": all} {
		response := f.Call("/projects/"+id+"/audit"+query, "GET", nil, "")
		if want < 0 {
			if response.Status != 400 || response.ErrorCode() != "invalid_input" {
				t.Errorf("%s: %d %s", query, response.Status, response.Body)
			}
			continue
		}
		if items, _ := response.Expect(200, "").Object().Get("items"); len(items.([]any)) != want {
			t.Errorf("%s: %d items", query, len(items.([]any)))
		}
	}
	first, _ := f.Call("/projects/"+id+"/audit", "GET", nil, "").Object().Get("items")
	sequence, _ := first.([]any)[0].(*jsjson.Object).Number("sequence")
	if got := count(fmt.Sprintf("?after=%v", sequence)); got != all-1 {
		t.Fatalf("after the first entry: %d", got)
	}
	f.Call("/projects/"+id+"/audit", "GET", nil, "test-nobody-token").Expect(401, "unauthenticated")
}

func feedback(projectID string, n int) *jsjson.Object {
	return jsjson.Obj("id", fmt.Sprintf("feedback-%03d", n), "projectId", projectID, "revision", 0, "createdAt", 1, "updatedAt", 1,
		"targetType", "run", "targetId", "run", "body", "note", "authorId", "admin")
}

// A collection is read a hundred records at a time; the last of a full page is the next cursor.
func TestPagesACollectionAHundredRecordsAtATime(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	for n := range 101 {
		f.Put("feedback", feedback(id, n))
	}
	page := f.Call("/projects/"+id+"/collections/feedback", "GET", nil, "").Expect(200, "").Object()
	items, _ := page.Get("items")
	next, _ := page.Get("nextCursor")
	if len(items.([]any)) != 100 || next != "feedback-099" {
		t.Fatalf("%d items, next %v", len(items.([]any)), next)
	}
	rest := f.Call("/projects/"+id+"/collections/feedback?after=feedback-099", "GET", nil, "").Expect(200, "").Object()
	items, _ = rest.Get("items")
	next, _ = rest.Get("nextCursor")
	if len(items.([]any)) != 1 || next != nil {
		t.Fatalf("%d items, next %v", len(items.([]any)), next)
	}
	f.Call("/projects/"+id+"/collections/feedback?after=a&after=b", "GET", nil, "").Expect(400, "invalid_input")
}

func controlJob(projectID, id, state string, result any, failure any) *jsjson.Object {
	return jsjson.Obj("id", id, "projectId", projectID, "revision", 0, "createdAt", 1, "updatedAt", 1, "action", "pull_merge",
		"targetId", "pull", "expectedRevision", nil, "exampleIds", []any{}, "actorId", "admin", "state", state,
		"result", result, "error", failure, "startedAt", nil, "completedAt", nil)
}

func TestAnswersAControlJobsStateResultAndFailure(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	other := text(t, f.CreateProject("Other project", "team/other"), "id")
	f.Put("controlJobs", controlJob(id, "completed", "completed", jsjson.Obj("count", 2), nil))
	f.Put("controlJobs", controlJob(id, "running", "running", jsjson.Obj("count", 2), nil))
	f.Put("controlJobs", controlJob(id, "failed", "failed", nil, "provider_denied"))
	f.Put("controlJobs", controlJob(other, "elsewhere", "completed", nil, nil))
	for job, want := range map[string]string{
		"completed": `{"state":"completed","result":{"count":2},"error":null}`,
		"running":   `{"state":"running","result":null,"error":null}`,
		"failed":    `{"state":"failed","result":null,"error":{"code":"provider_denied","message":"외부 서비스 접근 권한을 확인해 주세요."}}`,
	} {
		if response := f.Call("/projects/"+id+"/control-jobs/"+job, "GET", nil, ""); response.Status != 200 || string(response.Body) != want {
			t.Errorf("%s: %s", job, response.Body)
		}
	}
	f.Call("/projects/"+id+"/control-jobs/elsewhere", "GET", nil, "").Expect(404, "not_found")
	f.Call("/projects/"+id+"/control-jobs/missing", "GET", nil, "").Expect(404, "not_found")
}

// readiness is a runner that answers the readiness its probes recorded (none when checked is nil) and counts
// the probes it is asked for, which the settings must not ask for.
type readiness struct {
	runtimeplatform.Runner
	checked *runtimeplatform.CheckedReadiness
	probes  *atomic.Int32
}

func (r readiness) Readiness(context.Context) (runtimeplatform.ToolReadiness, error) {
	r.probes.Add(1)
	return runtimeplatform.ToolReadiness{}, nil
}

func (r readiness) RecordedReadiness(context.Context) (*runtimeplatform.CheckedReadiness, error) {
	return r.checked, nil
}

// The settings answer the readiness last recorded for the runtime's image without probing the runtime, and
// that the tools were not checked yet when none was recorded.
func TestAnswersTheSettingsToASignedInUser(t *testing.T) {
	origins := `{"origins":["https://api.github.com","https://codecommit.ap-northeast-1.amazonaws.com"],`
	codex := "0.1.0"
	recorded := &runtimeplatform.CheckedReadiness{ImageRevision: strings.Repeat("a", 40), ObservedAt: 1_700_000_000_000,
		Readiness: rt.RuntimeProbeReadiness{Runtime: true, Codex: &codex, ModelConfigured: true}}
	for _, c := range []struct {
		name    string
		checked *runtimeplatform.CheckedReadiness
		want    string
	}{
		{"recorded", recorded, origins + `"tools":{"runtime":true,"codex":"0.1.0","adrWriter":null,"ontologyWriter":null,` +
			`"modelConfigured":true},"toolsCheckedAt":1700000000000}`},
		{"not checked yet", nil, origins + `"tools":null,"toolsCheckedAt":null}`},
	} {
		t.Run(c.name, func(t *testing.T) {
			probes := &atomic.Int32{}
			f := routetest.New(t, routetest.Options{Runner: readiness{checked: c.checked, probes: probes}})
			f.Call("/settings", "GET", nil, "not-a-token").Expect(401, "unauthenticated")
			response := f.Call("/settings", "GET", nil, "").Expect(200, "")
			if string(response.Body) != c.want {
				t.Fatalf("settings %s", response.Body)
			}
			if probes.Load() != 0 {
				t.Fatalf("the settings probed the runtime %d times", probes.Load())
			}
		})
	}
}

// re-adds a removed member and registers the same reviewer again with its history intact: the membership added
// again continues the removed one's revisions.
func TestReAddsARemovedMemberAtItsNextRevision(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	f.AddUser("contributor")
	f.Call("/projects/"+id+"/members/contributor", "PUT", jsjson.Obj("role", "contributor"), "").Expect(200, "")
	f.Call("/projects/"+id+"/reviewers/contributor", "PUT", jsjson.Obj("identity", "contributor-login"), "").Expect(200, "")
	f.Call("/projects/"+id+"/members/contributor", "PUT", jsjson.Obj("role", nil), "").Expect(200, "")
	f.Call("/projects/"+id+"/members/contributor", "PUT", jsjson.Obj("role", "viewer"), "").Expect(200, "")
	state := f.Call("/projects/"+id+"/state", "GET", nil, "").Expect(200, "").Object()
	members, _ := state.Get("members")
	for _, item := range members.([]any) {
		member := item.(*jsjson.Object)
		if text(t, member, "userId") == "contributor" {
			if number(t, member, "revision") != 2 || text(t, member, "role") != "viewer" {
				t.Fatalf("member %s", jsjson.MustStringify(member))
			}
			return
		}
	}
	t.Fatal("the member is back")
}

// A member is a user of the installation: an id that is none, or a disabled user's, is not found. It says nothing
// about the administrator's own sign-in, and nothing changes.
func TestAMemberWhoIsNoEnabledUserIsNotFound(t *testing.T) {
	t.Parallel()
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	f.AddUser("left")
	f.Put("users", f.Record("users", "left").Set("enabled", false))
	before := f.Everything()
	for _, user := range []string{"nobody", "left"} {
		f.Call("/projects/"+id+"/members/"+user, "PUT", jsjson.Obj("role", "viewer"), "").Expect(404, "not_found")
		f.Call("/projects/"+id+"/requests", "POST", jsjson.Obj("title", "Title", "body", "Body", "assigneeId", user), "").Expect(404, "not_found")
	}
	if f.Everything() != before {
		t.Fatal("a refused change wrote something")
	}
}

// An administrator sets the total tokens of a request on a profile as on MILO.md: within the same bounds, and the
// stored profile holds it.
func TestAProfileTakesATokenLimit(t *testing.T) {
	t.Parallel()
	f := routetest.New(t, routetest.Options{})
	project := f.CreateProject("Test project", "team/repository")
	id, active := text(t, project, "id"), text(t, project, "profileId")
	create := func(limits *jsjson.Object) routetest.Response {
		current := f.Record("projects", id)
		return f.Call("/projects/"+id+"/profiles", "POST", jsjson.Obj("name", "Limited", "checks", []any{}, "requiredCi", []any{},
			"limits", limits, "stages", []any{"baseline", "ontology", "analysis", "decision", "change"}, "harnessInstructions", "",
			"extensions", []any{}, "parentId", active, "revision", number(t, current, "revision")), "")
	}
	for _, refused := range []any{0, 1.5, domain.MaxTokenLimit + 1, "1000"} {
		create(jsjson.Obj("activeMs", 60000, "rounds", 3, "tokens", refused)).Expect(400, "invalid_input")
	}
	for _, tokens := range []any{1, domain.MaxTokenLimit} {
		answer := create(jsjson.Obj("activeMs", 60000, "rounds", 3, "tokens", tokens)).Expect(200, "").Object()
		stored := f.Record("profiles", text(t, answer, "id"))
		limits, _ := stored.Get("limits")
		if got := number(t, limits.(*jsjson.Object), "tokens"); fmt.Sprint(got) != fmt.Sprint(float64(tokens.(int))) {
			t.Fatalf("stored tokens %v, want %v", got, tokens)
		}
	}
}

// Five people who read the state at once after each of ten changes all find that change in their next answer, so
// how soon a screen shows it is only how often the screen asks.
func TestTheNextStateHoldsTheChangeForEveryReader(t *testing.T) {
	t.Parallel()
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	readers := []string{"one", "two", "three", "four", "five"}
	for _, reader := range readers {
		f.AddUser(reader)
		f.Call("/projects/"+id+"/members/"+reader, "PUT", jsjson.Obj("role", "viewer"), "").Expect(200, "")
	}
	for change := range 10 {
		title := fmt.Sprintf("Request %d", change)
		f.Call("/projects/"+id+"/requests", "POST", jsjson.Obj("title", title, "body", "Body"), "").Expect(200, "")
		answers := make([]routetest.Response, len(readers))
		var reading sync.WaitGroup
		for i, reader := range readers {
			reading.Go(func() { answers[i] = f.Call("/projects/"+id+"/state", "GET", nil, "test-"+reader+"-token") })
		}
		reading.Wait()
		for i, answer := range answers {
			requests, _ := answer.Expect(200, "").Object().Get("requests")
			if !slices.ContainsFunc(requests.([]any), func(item any) bool { return text(t, item.(*jsjson.Object), "title") == title }) {
				t.Fatalf("%s does not see %q in the next state", readers[i], title)
			}
		}
	}
}

// The state names every member by its user, read at once, in the members' order; a member whose user is gone
// fails the state as not found.
func TestTheStateNamesEveryMemberByItsUser(t *testing.T) {
	f := routetest.New(t, routetest.Options{})
	id := text(t, f.CreateProject("Test project", "team/repository"), "id")
	for _, user := range []string{"carol", "bob"} {
		f.AddUser(user)
		f.Call("/projects/"+id+"/members/"+user, "PUT", jsjson.Obj("role", "contributor"), "").Expect(200, "")
	}
	state := f.Call("/projects/"+id+"/state", "GET", nil, "").Expect(200, "").Object()
	members, _ := state.Get("members")
	names := map[string]string{}
	for _, item := range members.([]any) {
		member := item.(*jsjson.Object)
		names[text(t, member, "userId")] = text(t, member, "name")
	}
	if len(names) != 3 || names["admin"] != "Test operator" || names["carol"] != "carol" || names["bob"] != "bob" {
		t.Fatalf("names %v", names)
	}
	f.DB.Remove("users", "bob")
	f.Call("/projects/"+id+"/state", "GET", nil, "").Expect(404, "not_found")
}
