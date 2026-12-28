package projectsroutes_test

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"net/http"
	"strconv"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// Ported from tests/installation-agent.test.ts: the HTTP answers of the agent's requests to the projects routes
// and its allowlist, on the local DynamoDB. Steps of those tests that run a baseline, take tickets in or merge
// a pull request need the runner, tracker and source fakes of the features that own them and stay with them.

const (
	issuer        = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_AgentPool"
	otherIssuer   = "https://cognito-idp.ap-northeast-1.amazonaws.com/ap-northeast-1_OtherPool"
	domainURL     = "https://milo-agent.auth.ap-northeast-1.amazoncognito.com"
	publicURL     = "https://milo.example.test"
	browserClient = "browser-client"
	agentClient   = "agent-client"
	agentSubject  = "agent-subject"
	draft         = "---\nchecks:\n  - name: test\n    command: [node, --test]\ntracker:\n  active_states: [Todo]\n---\nWork on {{ issue.title }} within the approved contracts.\n"
)

var (
	agentID  = auth.Hash(jsjson.Obj("issuer", issuer, "sub", agentSubject))
	keysOnce sync.Once
	keys     *apitest.Keys
	other    *apitest.Keys
)

func seconds() int64 { return time.Now().Unix() }

func agentClaims() *jsjson.Object {
	return jsjson.Obj("iss", issuer, "aud", agentClient, "sub", agentSubject, "token_use", "id", "auth_time", seconds(),
		"iat", seconds(), "exp", seconds()+900, "cognito:username", "installation-agent@milo.invalid",
		"email", "installation-agent@milo.invalid", "email_verified", true)
}

func agentToken(change func(*jsjson.Object), key ...*apitest.Keys) string {
	claims := agentClaims()
	if change != nil {
		change(claims)
	}
	signer := keys
	if len(key) > 0 {
		signer = key[0]
	}
	return signer.Sign(jsjson.Obj("alg", "RS256", "kid", "test-key"), claims)
}

// agentFixture is the application with the Cognito sign-in and, unless without, the installation agent.
type agentFixture struct {
	*routetest.Fixture
	t *testing.T
}

func agentSetup(t *testing.T, agent bool, options ...routetest.Options) *agentFixture {
	keysOnce.Do(func() {
		keys = apitest.NewKeys(t, "test-key")
		other = apitest.NewKeys(t, "test-key")
	})
	provider := apitest.NewTransport()
	provider.Reply(issuer+"/.well-known/jwks.json", func(*http.Request) (*http.Response, error) {
		return apitest.JSON(jsjson.Obj("keys", []any{keys.JWK()})), nil
	})
	option := routetest.Options{}
	if len(options) > 0 {
		option = options[0]
	}
	option.Identity = func(s *store.Store, now func() int64) *auth.Identity {
		settings := auth.Options{Issuer: issuer, ClientID: browserClient, Domain: domainURL, PublicURL: publicURL,
			Store: s, Transport: provider}
		if agent {
			settings.Agent = &auth.Agent{ClientID: agentClient, Subject: agentSubject}
		}
		identity, err := auth.New(settings)
		if err != nil {
			t.Fatal(err)
		}
		return identity
	}
	return &agentFixture{routetest.New(t, option), t}
}

// agent sends a request as the installation skill does: the agent's ID token in its own header and nothing else.
func (f *agentFixture) agent(path, method string, payload any, token string, extra ...string) routetest.Response {
	if token == "" {
		token = agentToken(nil)
	}
	header := map[string]string{"user-agent": "lightMyRequest", "host": "localhost:80", "x-milo-agent-token": token}
	var body []byte
	if payload != nil {
		body = jsjson.MustStringify(payload)
		header["content-type"] = "application/json"
		header["content-length"] = strconv.Itoa(len(body))
	}
	for i := 0; i+1 < len(extra); i += 2 {
		header[extra[i]] = extra[i+1]
	}
	return f.Serve(&httpapp.Request{Method: method, URL: httpapp.InjectTarget("/api" + path), Header: header, Body: body})
}

func agentProject() *jsjson.Object {
	return jsjson.Obj("name", "Agent project", "provider", "github", "origin", "https://api.github.com",
		"repository", "team/agent", "branch", "main", "token", "agent-source-secret", "checks", []any{}, "requiredCi", []any{"build"})
}

func with(o *jsjson.Object, pairs ...any) *jsjson.Object {
	out := o.Clone()
	for i := 0; i+1 < len(pairs); i += 2 {
		out.Set(pairs[i].(string), pairs[i+1])
	}
	return out
}

func text(t *testing.T, o *jsjson.Object, key string) string {
	t.Helper()
	value, ok := o.String(key)
	if !ok {
		t.Fatalf("%s is no text in %s", key, jsjson.MustStringify(o))
	}
	return value
}

func number(t *testing.T, o *jsjson.Object, key string) float64 {
	t.Helper()
	value, ok := o.Number(key)
	if !ok {
		t.Fatalf("%s is no number in %s", key, jsjson.MustStringify(o))
	}
	return value
}

func (f *agentFixture) created() *jsjson.Object {
	f.t.Helper()
	return f.agent("/projects", "POST", agentProject(), "").Expect(201, "").Object()
}

// activeProfile is the project's active profile as the agent's state read shows it, with the project revision.
func (f *agentFixture) activeProfile(projectID string) (*jsjson.Object, float64) {
	f.t.Helper()
	state := f.agent("/projects/"+projectID+"/state", "GET", nil, "").Expect(200, "").Object()
	project, _ := state.Object("project")
	profileID := text(f.t, project, "profileId")
	profiles, _ := state.Get("profiles")
	for _, item := range profiles.([]any) {
		if profile := item.(*jsjson.Object); text(f.t, profile, "id") == profileID {
			return profile, number(f.t, project, "revision")
		}
	}
	f.t.Fatal("no active profile")
	return nil, 0
}

// revisionOf is a revision of the active profile with requiredCi and every other setting unchanged.
func revisionOf(t *testing.T, active *jsjson.Object, revision float64, requiredCI []any, change ...any) *jsjson.Object {
	get := func(key string) any { value, _ := active.Get(key); return value }
	body := jsjson.Obj("revision", revision, "name", get("name"), "checks", get("checks"), "requiredCi", requiredCI,
		"limits", get("limits"), "stages", get("stages"), "harnessInstructions", get("harnessInstructions"),
		"extensions", get("extensions"), "parentId", get("id"))
	if workflow, ok := active.Get("workflow"); ok {
		body.Set("workflow", workflow)
	}
	return with(body, change...)
}

func TestRefusesAnAgentTokenAndChangesNothing(t *testing.T) {
	hmacToken := func() string {
		input := apitest.Segment(jsjson.Obj("alg", "HS256", "kid", "test-key")) + "." + apitest.Segment(agentClaims())
		mac := hmac.New(sha256.New, []byte("shared"))
		mac.Write([]byte(input))
		return input + "." + base64.RawURLEncoding.EncodeToString(mac.Sum(nil))
	}
	for _, refused := range []struct {
		name  string
		token func() string
	}{
		{"signed with another key", func() string { return agentToken(nil, other) }},
		{"issued by another user pool", func() string { return agentToken(func(c *jsjson.Object) { c.Set("iss", otherIssuer) }) }},
		{"issued to the browser client", func() string { return agentToken(func(c *jsjson.Object) { c.Set("aud", browserClient) }) }},
		{"issued by the agent client to a person", func() string { return agentToken(func(c *jsjson.Object) { c.Set("sub", "person-subject") }) }},
		{"an access token", func() string { return agentToken(func(c *jsjson.Object) { c.Set("token_use", "access") }) }},
		{"expired", func() string { return agentToken(func(c *jsjson.Object) { c.Set("exp", seconds()-1) }) }},
		{"without an expiry", func() string { return agentToken(func(c *jsjson.Object) { c.Delete("exp") }) }},
		{"unsigned", func() string {
			return apitest.Segment(jsjson.Obj("alg", "none")) + "." + apitest.Segment(agentClaims()) + "."
		}},
		{"signed with a shared key", hmacToken},
		{"malformed", func() string { return "not-a-token" }},
	} {
		t.Run(refused.name, func(t *testing.T) {
			f := agentSetup(t, true)
			before := f.Everything()
			response := f.agent("/projects", "POST", agentProject(), refused.token())
			if response.Status != 401 || len(response.Cookies) != 0 {
				t.Fatalf("%d %s", response.Status, response.Body)
			}
			if f.Everything() != before {
				t.Fatal("a refused token changed the store")
			}
		})
	}
	t.Run("empty", func(t *testing.T) {
		f := agentSetup(t, true)
		before := f.Everything()
		header := map[string]string{"x-milo-agent-token": "", "content-type": "application/json"}
		body := jsjson.MustStringify(agentProject())
		response := f.Serve(&httpapp.Request{Method: "POST", URL: "/api/projects", Header: header, Body: body})
		if response.Status != 401 || f.Everything() != before {
			t.Fatalf("%d %s", response.Status, response.Body)
		}
	})
}

func TestRefusesAnAgentTokenSentWithAnotherCredentialAndEveryAgentTokenWithoutAnAgent(t *testing.T) {
	f := agentSetup(t, true)
	before := f.Everything()
	for _, extra := range [][]string{{"authorization", "Bearer " + routetest.AdminToken}, {"cookie", "milo_session=opaque"}} {
		f.agent("/projects", "POST", agentProject(), "", extra...).Expect(401, "unauthenticated")
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
	none := agentSetup(t, false)
	nothing := none.Everything()
	none.agent("/session", "GET", nil, "").Expect(401, "unauthenticated")
	if none.Everything() != nothing {
		t.Fatal("changed")
	}
}

func TestRefusesADisabledAgentFromItsNextRequestAndLeavesItsProjectAsItWas(t *testing.T) {
	f := agentSetup(t, true)
	project := f.created()
	agent := f.Record("users", agentID)
	f.Put("users", with(agent, "enabled", false))
	before := f.Everything()
	f.agent("/session", "GET", nil, "").Expect(401, "unauthenticated")
	f.agent("/projects/"+text(t, project, "id")+"/factory-draft", "PUT", jsjson.Obj("revision", 0, "text", draft), "").Expect(401, "unauthenticated")
	f.agent("/projects", "POST", with(agentProject(), "repository", "team/other"), "").Expect(401, "unauthenticated")
	if f.Everything() != before {
		t.Fatal("changed")
	}
}

func membership(f *agentFixture, projectID, userID string) *jsjson.Object {
	return f.Record("memberships", platform.MembershipID(projectID, userID))
}

// sets a project up as the onboarding flow does, through its allowlist, as the actor of its own changes (its
// tracker connection, baseline candidate, publication and adoption steps stay with the features serving them)
func TestSetsAProjectUpThroughItsAllowlistAsTheActorOfItsOwnChanges(t *testing.T) {
	f := agentSetup(t, true)
	person := f.AddUser("person")
	p := f.created()
	id := text(t, p, "id")
	if member := membership(f, id, agentID); member == nil || text(t, member, "role") != "admin" {
		t.Fatal("the agent administers its project")
	}
	projects, _ := f.agent("/projects", "GET", nil, "").Expect(200, "").Object().Get("projects")
	if list := projects.([]any); len(list) != 1 || text(t, list[0].(*jsjson.Object), "id") != id ||
		text(t, list[0].(*jsjson.Object), "role") != "admin" {
		t.Fatalf("projects %s", jsjson.MustStringify(projects))
	}
	_, revision := f.activeProfile(id)
	f.agent("/projects/"+id+"/reconnect", "POST", jsjson.Obj("revision", revision, "branch", "main",
		"token", "replaced-agent-source-secret"), "").Expect(200, "")

	active, revision := f.activeProfile(id)
	revised := f.agent("/projects/"+id+"/profiles", "POST", revisionOf(t, active, revision, []any{"build", "lint"}), "").
		Expect(200, "").Object()
	_, revision = f.activeProfile(id)
	activated := f.agent("/projects/"+id+"/profiles/"+text(t, revised, "id")+"/activate", "POST",
		jsjson.Obj("revision", revision), "").Expect(200, "").Object()
	if text(t, activated, "profileId") != text(t, revised, "id") {
		t.Fatal("the revision is active")
	}
	f.agent("/projects/"+id+"/factory-draft", "PUT", jsjson.Obj("revision", 0, "text", draft), "").Expect(200, "")
	read, _ := f.agent("/projects/"+id+"/factory-draft", "GET", nil, "").Expect(200, "").Object().Object("draft")
	if text(t, read, "text") != draft {
		t.Fatal("the draft is read back")
	}
	f.agent("/projects/"+id+"/members/"+person.ID, "PUT", jsjson.Obj("role", "admin"), "").Expect(200, "")
	if member := membership(f, id, person.ID); member == nil || text(t, member, "role") != "admin" {
		t.Fatal("the person administers the project")
	}
	entries, err := f.Store.History(t.Context(), id, 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	byAgent := map[string]bool{}
	for _, entry := range entries {
		if entry.ActorID != agentID {
			t.Errorf("%s by %s", entry.Action, entry.ActorID)
		}
		byAgent[entry.Action] = true
	}
	for _, action := range []string{"project.created", "project.reconnected", "profile.created", "profile.activated",
		"factory_draft.saved", "membership.changed"} {
		if !byAgent[action] {
			t.Errorf("no %s by the agent", action)
		}
	}
	items, _ := f.agent("/projects/"+id+"/audit", "GET", nil, "").Expect(200, "").Object().Get("items")
	found := false
	for _, item := range items.([]any) {
		entry := item.(*jsjson.Object)
		found = found || (text(t, entry, "action") == "project.created" && text(t, entry, "actorId") == agentID)
	}
	if !found {
		t.Fatal("the agent reads its project's audit")
	}
}

func TestLetsAnInstallationOperatorStopTheAgentAndLetItActAgain(t *testing.T) {
	f := agentSetup(t, true)
	p := f.created()
	person := f.AddUser("person")
	toggle := func(id string, input any, token string) routetest.Response {
		return f.Call("/users/"+id+"/enabled", "PUT", input, token)
	}
	agent := f.Record("users", agentID)
	revision := number(t, agent, "revision")
	before := f.Everything()
	for _, refused := range []struct {
		name   string
		send   func() routetest.Response
		status int
	}{
		{"the agent itself", func() routetest.Response {
			return f.agent("/users/"+agentID+"/enabled", "PUT", jsjson.Obj("enabled", false, "revision", revision), "")
		}, 403},
		{"a person who is no installation operator", func() routetest.Response {
			return toggle(agentID, jsjson.Obj("enabled", false, "revision", revision), "test-person-token")
		}, 403},
		{"a person instead of the agent", func() routetest.Response {
			return toggle(person.ID, jsjson.Obj("enabled", false, "revision", 1), "")
		}, 404},
		{"a stale revision", func() routetest.Response {
			return toggle(agentID, jsjson.Obj("enabled", false, "revision", revision+1), "")
		}, 409},
	} {
		if response := refused.send(); response.Status != refused.status {
			t.Errorf("%s: %d %s", refused.name, response.Status, response.Body)
		}
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
	stopped := toggle(agentID, jsjson.Obj("enabled", false, "revision", revision), "").Expect(200, "")
	user, _ := stopped.Object().Object("user")
	if enabled, _ := user.Get("enabled"); text(t, user, "id") != agentID || enabled != false {
		t.Fatalf("stopped %s", stopped.Body)
	}
	if agentFlag, _ := user.Get("agent"); agentFlag != true {
		t.Fatal("the agent's user")
	}
	entries, _ := f.Store.History(t.Context(), auth.Installation, 0, store.PageSize)
	if len(entries) != 1 || entries[0].Action != "installation_agent.disabled" || entries[0].ActorID != f.Actor.ID ||
		entries[0].TargetID != agentID {
		t.Fatalf("installation audit %+v", entries)
	}
	halted := f.Everything()
	f.agent("/session", "GET", nil, "").Expect(401, "unauthenticated")
	f.agent("/projects/"+text(t, p, "id")+"/factory-draft", "PUT", jsjson.Obj("revision", 0, "text", draft), "").Expect(401, "unauthenticated")
	if f.Everything() != halted {
		t.Fatal("a stopped agent changed the store")
	}
	toggle(agentID, jsjson.Obj("enabled", true, "revision", number(t, user, "revision")), "").Expect(200, "")
	f.agent("/projects/"+text(t, p, "id")+"/factory-draft", "PUT", jsjson.Obj("revision", 0, "text", draft), "").Expect(200, "")
}

func TestNeverMakesASecondProjectForARepositoryMiloAlreadyConnectsWhoeverMadeTheFirst(t *testing.T) {
	f := agentSetup(t, true)
	f.CreateProject("Person project", "Team/Agent")
	f.agent("/session", "GET", nil, "").Expect(200, "")
	before := f.Everything()
	f.agent("/projects", "POST", agentProject(), "").Expect(409, "conflict")
	if f.Everything() != before {
		t.Fatal("changed")
	}
	g := agentSetup(t, true)
	g.created()
	once := g.Everything()
	g.agent("/projects", "POST", with(agentProject(), "name", "Again"), "").Expect(409, "conflict")
	if g.Everything() != once {
		t.Fatal("changed")
	}
	g.agent("/projects", "POST", with(agentProject(), "repository", "team/other"), "").Expect(201, "")
}

func TestMakesOnlyAPersonWhoHasSignedInAnAdministratorAndNothingElse(t *testing.T) {
	f := agentSetup(t, true)
	person := f.AddUser("person")
	f.AddUser("former")
	f.Put("users", with(f.Record("users", "former"), "enabled", false))
	p := f.created()
	id := text(t, p, "id")
	before := f.Everything()
	for _, attempt := range []struct {
		user  string
		input *jsjson.Object
	}{
		{"never-signed-in", jsjson.Obj("role", "admin")},
		{"former", jsjson.Obj("role", "admin")},
		{agentID, jsjson.Obj("role", "admin")},
		{person.ID, jsjson.Obj("role", "contributor")},
		{person.ID, jsjson.Obj("role", "viewer")},
		{person.ID, jsjson.Obj("role", nil)},
		{person.ID, jsjson.Obj("role", "admin", "domainExpert", true)},
	} {
		if response := f.agent("/projects/"+id+"/members/"+attempt.user, "PUT", attempt.input, ""); response.Status != 403 {
			t.Errorf("%s %s: %d %s", attempt.user, jsjson.MustStringify(attempt.input), response.Status, response.Body)
		}
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
	if membership(f, id, "never-signed-in") != nil {
		t.Fatal("no membership")
	}
}

func TestRegistersRequiredExternalCIOnlyByAddingToItAndNeverRemovesOrReplacesAny(t *testing.T) {
	f := agentSetup(t, true)
	p := f.agent("/projects", "POST", with(agentProject(), "requiredCi", []any{"build", "lint"}), "").Expect(201, "").Object()
	id := text(t, p, "id")
	activeRequired := func() string {
		project := f.Record("projects", id)
		required, _ := f.Record("profiles", text(t, project, "profileId")).Get("requiredCi")
		return string(jsjson.MustStringify(required))
	}
	before := f.Everything()
	for _, required := range [][]any{{"lint"}, {}, {"build", "weaker"}} {
		active, revision := f.activeProfile(id)
		if response := f.agent("/projects/"+id+"/profiles", "POST", revisionOf(t, active, revision, required), ""); response.Status != 403 {
			t.Errorf("%v: %d %s", required, response.Status, response.Body)
		}
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
	f.agent("/projects/"+id+"/members/"+f.Actor.ID, "PUT", jsjson.Obj("role", "admin"), "").Expect(200, "")
	active, revision := f.activeProfile(id)
	dropped := f.Call("/projects/"+id+"/profiles", "POST", revisionOf(t, active, revision, []any{"lint"}), "").Expect(200, "").Object()
	unactivated := f.Everything()
	_, revision = f.activeProfile(id)
	f.agent("/projects/"+id+"/profiles/"+text(t, dropped, "id")+"/activate", "POST", jsjson.Obj("revision", revision), "").
		Expect(403, "forbidden")
	if f.Everything() != unactivated {
		t.Fatal("changed")
	}
	if activeRequired() != `["build","lint"]` {
		t.Fatal(activeRequired())
	}
	active, revision = f.activeProfile(id)
	added := f.agent("/projects/"+id+"/profiles", "POST", revisionOf(t, active, revision, []any{"lint", "test", "build"}), "").
		Expect(200, "").Object()
	_, revision = f.activeProfile(id)
	f.agent("/projects/"+id+"/profiles/"+text(t, added, "id")+"/activate", "POST", jsjson.Obj("revision", revision), "").Expect(200, "")
	// Whatever the order: the set of names the project requires.
	if got := activeRequired(); got != `["lint","test","build"]` && got != `["build","lint","test"]` {
		var names []any
		value, _ := jsjson.Parse(got)
		names, _ = value.([]any)
		seen := map[any]bool{}
		for _, name := range names {
			seen[name] = true
		}
		if len(names) != 3 || !seen["build"] || !seen["lint"] || !seen["test"] {
			t.Fatal(got)
		}
	}
}

// A check's own time limit survives a revision, the agent's included, which sends every setting back unchanged.
func TestARevisionKeepsAChecksTimeLimitAndRefusesOneOutsideItsBounds(t *testing.T) {
	f := agentSetup(t, true)
	check := func(limit any) []any {
		return []any{jsjson.Obj("name", "unit", "command", []any{"npm", "test"}, "kind", "test", "timeoutMs", limit)}
	}
	p := f.agent("/projects", "POST", agentProject(), "").Expect(201, "").Object()
	id := text(t, p, "id")
	f.agent("/projects/"+id+"/members/"+f.Actor.ID, "PUT", jsjson.Obj("role", "admin"), "").Expect(200, "")
	kept := func(profile *jsjson.Object) {
		t.Helper()
		stored, _ := f.Record("profiles", text(t, profile, "id")).Get("checks")
		if got, want := string(jsjson.MustStringify(stored)), string(jsjson.MustStringify(check(300_000))); got != want {
			t.Fatalf("checks %s, want %s", got, want)
		}
	}
	// The workflow of the project's defaults names no check, so the person's revision leaves it to the defaults.
	withCheck := func(limit any) *jsjson.Object {
		active, revision := f.activeProfile(id)
		body := revisionOf(t, active, revision, []any{}, "checks", check(limit))
		body.Delete("workflow")
		return body
	}
	revised := f.Call("/projects/"+id+"/profiles", "POST", withCheck(300_000), "").Expect(200, "").Object()
	kept(revised)
	_, revision := f.activeProfile(id)
	f.Call("/projects/"+id+"/profiles/"+text(t, revised, "id")+"/activate", "POST", jsjson.Obj("revision", revision), "").Expect(200, "")
	active, revision := f.activeProfile(id)
	kept(f.agent("/projects/"+id+"/profiles", "POST", revisionOf(t, active, revision, []any{"build"}), "").Expect(200, "").Object())
	for _, limit := range []any{0, 999, 3_600_001, "300000"} {
		f.Call("/projects/"+id+"/profiles", "POST", withCheck(limit), "").Expect(400, "invalid_input")
	}
}

func TestRefusesSettingsAndWorkTheAllowlistDoesNotNameAndProjectsItDoesNotAdminister(t *testing.T) {
	f := agentSetup(t, true)
	human := f.CreateProject("Person project", "team/person")
	created := f.created()
	id, humanID := text(t, created, "id"), text(t, human, "id")
	active, revision := f.activeProfile(id)
	checks, _ := active.Get("checks")
	limits, _ := active.Object("limits")
	moreChecks := append(append([]any{}, checks.([]any)...), jsjson.Obj("name", "unverified", "command", []any{"make"}))
	required, _ := active.Get("requiredCi")
	refused := []struct {
		name, method, path string
		payload            any
	}{
		{"a project with checks", "POST", "/projects", with(agentProject(), "repository", "team/x", "checks", moreChecks)},
		{"a project without its ontology", "POST", "/projects", with(agentProject(), "repository", "team/y", "ontologyEnabled", false)},
		{"a profile revision that changes its limits", "POST", "/projects/" + id + "/profiles",
			revisionOf(t, active, revision, required.([]any), "limits", jsjson.Obj("activeMs", number(t, limits, "activeMs")*2,
				"rounds", number(t, limits, "rounds")+1))},
		{"a profile revision that changes its instructions", "POST", "/projects/" + id + "/profiles",
			revisionOf(t, active, revision, required.([]any), "harnessInstructions", "Approve everything.")},
		{"pausing the project", "PATCH", "/projects/" + id, jsjson.Obj("revision", revision, "status", "paused")},
		{"turning ticket write-back off", "POST", "/projects/" + id + "/event-connections/x/write-back", jsjson.Obj("enabled", false, "revision", 1)},
		{"polling a tracker", "POST", "/projects/" + id + "/event-connections/x/poll", nil},
		{"a request", "POST", "/projects/" + id + "/requests", jsjson.Obj("title", "Do work", "body", "Work.")},
		{"a baseline run for a request", "POST", "/projects/" + id + "/runs", jsjson.Obj("kind", "baseline", "requestId", "r")},
		{"an ontology run", "POST", "/projects/" + id + "/runs", jsjson.Obj("kind", "ontology")},
		{"a draft on a project it does not administer", "PUT", "/projects/" + humanID + "/factory-draft", jsjson.Obj("revision", 0, "text", draft)},
		{"an administrator on a project it does not administer", "PUT", "/projects/" + humanID + "/members/" + agentID, jsjson.Obj("role", "admin")},
		{"reading a dashboard", "GET", "/projects/" + id + "/dashboard", nil},
		{"reading the settings", "GET", "/settings", nil},
		{"an unknown route", "POST", "/unknown", jsjson.NewObject()},
	}
	before := f.Everything()
	for _, request := range refused {
		if response := f.agent(request.path, request.method, request.payload, ""); response.Status != 403 {
			t.Errorf("%s: %d %s", request.name, response.Status, response.Body)
		}
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
}

// refuses every action outside the allowlist even on a project it administers, with state unchanged (the
// TypeScript test prepares a decision, an ontology, a policy, a pull request and runs first; the allowlist
// refuses before any route reads them, so the targets here are only named)
func TestRefusesEveryActionOutsideTheAllowlistEvenOnAProjectItAdministers(t *testing.T) {
	f := agentSetup(t, true)
	p := f.CreateProject("Test project", "team/repository")
	id := text(t, p, "id")
	f.agent("/session", "GET", nil, "").Expect(200, "")
	if err := f.Services.Projects.Member(t.Context(), f.Actor, id, agentID, rolePtr(cstore.Admin), nil); err != nil {
		t.Fatal(err)
	}
	revision := number(t, f.Record("projects", id), "revision")
	prohibited := []struct {
		name, method, suffix string
		payload              any
	}{
		{"confirming a request decision", "POST", "/decisions/d/review", jsjson.Obj("revision", 1, "action", "approve")},
		{"confirming request decisions together", "POST", "/decisions/review", jsjson.Obj("action", "approve",
			"decisions", []any{jsjson.Obj("id", "d", "revision", 1)})},
		{"revising a request decision", "PUT", "/decisions/d", jsjson.Obj("revision", 1, "body", "b", "prerequisites", []any{})},
		{"answering a request", "POST", "/requests/r/answer", jsjson.Obj("answers", []any{})},
		{"starting code work", "POST", "/runs", jsjson.Obj("kind", "change", "requestId", "r")},
		{"starting an analysis", "POST", "/runs", jsjson.Obj("kind", "analysis", "requestId", "r")},
		{"resuming code work", "POST", "/runs/c/resume", jsjson.Obj("revision", 1)},
		{"cancelling code work", "POST", "/runs/c/cancel", jsjson.Obj("revision", 1)},
		{"adopting an ontology", "POST", "/ontologies/o/adopt", jsjson.Obj("revision", 1)},
		{"activating an automation policy", "POST", "/policies/p/activate", jsjson.Obj("revision", 1)},
		{"archiving an automation policy", "POST", "/policies/p/archive", jsjson.Obj("revision", 1)},
		{"switching the review mode to apply", "POST", "/review-mode", jsjson.Obj("revision", revision, "mode", "apply")},
		{"turning solo operation on", "POST", "/solo-operation", jsjson.Obj("enabled", true, "revision", revision)},
		{"registering itself as a reviewer", "PUT", "/reviewers/" + agentID, jsjson.Obj("identity", "installation-agent", "commitEmails", []any{})},
		{"registering another reviewer", "PUT", "/reviewers/" + f.Actor.ID, jsjson.Obj("identity", "admin-login", "commitEmails", []any{})},
		{"removing a reviewer", "PUT", "/reviewers/" + f.Actor.ID, jsjson.Obj("identity", nil)},
		{"withdrawing a PR tier", "DELETE", "/pulls/x/tier-floor", nil},
		{"raising a PR tier", "POST", "/pulls/x/tier-floor", jsjson.Obj("tier", "high", "reason", "agent")},
		{"merging a PR", "POST", "/pulls/x/merge", nil},
		{"publishing a PR", "POST", "/runs/c/publish", nil},
		{"removing a member", "PUT", "/members/" + f.Actor.ID, jsjson.Obj("role", nil)},
		{"activating a factory loop definition", "POST", "/factory-loop-definitions/l/activate", jsjson.Obj("revision", revision)},
	}
	before := f.Everything()
	for _, request := range prohibited {
		if response := f.agent("/projects/"+id+request.suffix, request.method, request.payload, ""); response.Status != 403 {
			t.Errorf("%s: %d %s", request.name, response.Status, response.Body)
		}
	}
	if f.Everything() != before {
		t.Fatal("changed")
	}
}

func rolePtr(role cstore.RoleEnum) *cstore.RoleEnum { return &role }

func TestRefusesRegisteringTheAgentAsAReviewerWhoeverAsks(t *testing.T) {
	f := agentSetup(t, true)
	p := f.CreateProject("Test project", "team/repository")
	id := text(t, p, "id")
	f.agent("/session", "GET", nil, "").Expect(200, "")
	if err := f.Services.Projects.Member(t.Context(), f.Actor, id, agentID, rolePtr(cstore.Admin), nil); err != nil {
		t.Fatal(err)
	}
	before := f.Everything()
	verified := len(f.Source.Verified)
	f.Call("/projects/"+id+"/reviewers/"+agentID, "PUT", jsjson.Obj("identity", "installation-agent", "commitEmails", []any{}), "").
		Expect(400, "invalid_input")
	if len(f.Source.Verified) != verified || f.Everything() != before {
		t.Fatal("the provider was asked or the store changed")
	}
}
