package application_test

import (
	"cmp"
	"encoding/json"
	"io/fs"
	"maps"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"testing/fstest"

	"gopkg.in/yaml.v3"

	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/routes/routereplay"
	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"

	"github.com/haandol/milo/server/internal/jsjson"
)

// operation is one operation of the API document.
type operation struct {
	ID          string `yaml:"operationId"`
	Role        string `yaml:"x-milo-role"`
	Authority   string `yaml:"x-milo-authority"`
	Agent       bool   `yaml:"x-milo-agent"`
	RequestBody *struct {
		Content map[string]any `yaml:"content"`
	} `yaml:"requestBody"`
	Responses map[string]struct {
		Content map[string]any `yaml:"content"`
	} `yaml:"responses"`

	method, path string
}

// document is the API document a user's agent builds a screen from, with the schemas it takes from contracts/.
type document struct {
	operations map[string]operation // by "METHOD /api/projects/:projectId/…", as a route is registered
	schemas    *schemaset.Set
}

var pathParameter = regexp.MustCompile(`\{(\w+)\}`)

var read = sync.OnceValues(func() (*document, error) {
	contracts := filepath.Join(apitest.Root(), "contracts")
	raw, err := os.ReadFile(filepath.Join(contracts, "http", "openapi.yaml"))
	if err != nil {
		return nil, err
	}
	var typed struct {
		Paths map[string]map[string]operation `yaml:"paths"`
	}
	var whole any
	if err := yaml.Unmarshal(raw, &typed); err != nil {
		return nil, err
	}
	if err := yaml.Unmarshal(raw, &whole); err != nil {
		return nil, err
	}
	asJSON, err := json.Marshal(whole)
	if err != nil {
		return nil, err
	}
	files := fstest.MapFS{"http/openapi.json": {Data: asJSON}}
	if err := fs.WalkDir(os.DirFS(contracts), ".", func(path string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() || !strings.HasSuffix(path, ".json") {
			return err
		}
		data, err := os.ReadFile(filepath.Join(contracts, path))
		files[path] = &fstest.MapFile{Data: data}
		return err
	}); err != nil {
		return nil, err
	}
	d := &document{operations: map[string]operation{}}
	for path, methods := range typed.Paths {
		for method, op := range methods {
			op.method, op.path = strings.ToUpper(method), path
			d.operations[op.method+" "+pathParameter.ReplaceAllString(path, ":$1")] = op
			at := "/paths/" + strings.NewReplacer("~", "~0", "/", "~1").Replace(path) + "/" + method
			name := func(part, pointer string) {
				ref, _ := json.Marshal(map[string]string{"$ref": "../http/openapi.json#" + at + pointer + "/content/application~1json/schema"})
				files["operations/"+op.ID+"."+part+".json"] = &fstest.MapFile{Data: ref}
			}
			if op.RequestBody != nil && op.RequestBody.Content["application/json"] != nil {
				name("request", "/requestBody")
			}
			for status, answer := range op.Responses {
				if answer.Content["application/json"] != nil {
					name(status, "/responses/"+status)
				}
			}
		}
	}
	d.schemas = schemaset.New(files, nil)
	return d, nil
})

func contract(t *testing.T) *document {
	t.Helper()
	d, err := read()
	if err != nil {
		t.Fatal(err)
	}
	return d
}

func sortedKeys[V any](m map[string]V) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}

func TestTheDocumentHasExactlyTheOperationsTheServerServes(t *testing.T) {
	t.Parallel()
	served := routetest.New(t, routetest.Options{}).App.Routes()
	slices.Sort(served)
	documented := sortedKeys(contract(t).operations)
	for _, route := range served {
		if !slices.Contains(documented, route) {
			t.Errorf("%s is served and not in contracts/http/openapi.yaml", route)
		}
	}
	for _, route := range documented {
		if !slices.Contains(served, route) {
			t.Errorf("%s is in contracts/http/openapi.yaml and not served", route)
		}
	}
}

func TestTheInstallationAgentMayUseExactlyTheOperationsTheDocumentMarks(t *testing.T) {
	t.Parallel()
	allowed := routetest.New(t, routetest.Options{}).Access.AgentRoutes()
	d := contract(t)
	for _, route := range sortedKeys(d.operations) {
		if marked := d.operations[route].Agent; marked != slices.Contains(allowed, route) {
			t.Errorf("%s: x-milo-agent is %v and the server allows the agent: %v", route, marked, !marked)
		}
	}
}

// bodies are inputs of the operations no recorded request succeeded at; each passes the input checks, so that the
// answer says something about the caller.
var bodies = map[string]string{
	"publishBaseline":               `{"revision":1}`,
	"createEventConnection":         `{"provider":"github","origin":"https://api.github.com","scope":"example/orders","token":"token"}`,
	"confirmEvolution":              `{"revision":1,"targetIds":["target"]}`,
	"activateEvolution":             `{"revision":1,"projectRevision":1}`,
	"rejectEvolution":               `{"revision":1}`,
	"activateFactoryLoopDefinition": `{"revision":1}`,
	"validatePolicy":                `{"revision":1,"exampleIds":["example"]}`,
	"activatePolicy":                `{"revision":1}`,
	"pausePolicy":                   `{"revision":1}`,
	"generateReviewCandidate":       `{"revision":1,"kind":"decision"}`,
	"runReview":                     `{"revision":1}`,
	"setSoloOperation":              `{"enabled":true,"revision":1}`,
	"setAgentEnabled":               `{"enabled":true,"revision":1}`,
}

// A caller below the documented role is refused and changes nothing, and one with it is not refused for the role. An operation that
// reads its record first answers a caller without the role that there is none, as it answers everyone here.
func TestEveryOperationNeedsTheRoleTheDocumentStates(t *testing.T) {
	t.Parallel()
	d := contract(t)
	inputs := maps.Clone(bodies)
	for _, c := range routereplay.Load(t).Cases {
		op := d.operations[c.Route]
		if _, ok := inputs[op.ID]; !ok && c.Request.Payload != nil && c.Response.Status < 300 {
			inputs[op.ID] = *c.Request.Payload
		}
	}
	f := routetest.New(t, routetest.Options{Events: routereplay.NewTrackers(t)})
	projectID, _ := f.CreateProject("Orders", "example/orders").String("id")
	// From the least authority to the most: no session, no member, each project role, the installation operator.
	callers := []string{"nobody", "outsider", "viewer", "contributor", "manager", "operator"}
	tokens := map[string]string{"nobody": "no-token", "operator": routetest.AdminToken}
	for _, id := range callers[1:5] {
		f.AddUser(id)
		tokens[id] = "test-" + id + "-token"
	}
	for id, role := range map[string]string{"viewer": "viewer", "contributor": "contributor", "manager": "admin"} {
		f.Put("memberships", jsjson.Obj("id", platform.MembershipID(projectID, id), "projectId", projectID, "revision", 0,
			"createdAt", f.Now(), "updatedAt", f.Now(), "userId", id, "role", role))
	}
	least := map[string]string{"none": "nobody", "user": "outsider", "viewer": "viewer", "contributor": "contributor",
		"admin": "manager", "operator": "operator"}
	for _, route := range sortedKeys(d.operations) {
		op := d.operations[route]
		needed := slices.Index(callers, least[op.Role])
		if needed < 0 {
			t.Errorf("%s: x-milo-role %q is no role", route, op.Role)
			continue
		}
		path := strings.NewReplacer("{projectId}", projectID, "{kind}", "requests").Replace(op.path)
		path = pathParameter.ReplaceAllString(path, "11111111-1111-4111-8111-111111111111")
		before := f.Everything()
		for i, caller := range callers {
			// A caller who may do it does it last and once: the answer of one with less authority must not depend on
			// what the operation changed, and one more success shows nothing.
			if i > needed {
				break
			}
			if i == needed && f.Everything() != before {
				t.Errorf("%s changed something for a caller below %s", route, op.Role)
			}
			var payload any
			if op.RequestBody != nil {
				payload = routetest.Text(cmp.Or(inputs[op.ID], "{}"))
			}
			request := routetest.Request("", op.method, payload, tokens[caller])
			request.URL = path
			answer := f.Serve(request)
			refused := answer.Status == 401 || answer.Status == 403
			if i < needed && !refused && answer.ErrorCode() != "not_found" {
				t.Errorf("%s needs %s, and %s got %d %s", route, op.Role, caller, answer.Status, answer.Body)
			}
			// x-milo-authority narrows some roles further, and the login operations refuse for reasons of their own.
			if i == needed && refused && op.Authority == "" && op.Role != "none" {
				t.Errorf("%s needs %s, and %s was refused: %s", route, op.Role, caller, answer.Body)
			}
			if i == needed && answer.Status < 300 && op.Responses[strconv.Itoa(answer.Status)].Content["application/json"] != nil {
				if err := d.schemas.Validate("operations/"+op.ID+"."+strconv.Itoa(answer.Status), answer.Body); err != nil {
					t.Errorf("%s: the answer is not as documented: %v", route, err)
				}
			}
		}
	}
}

// storedAnswers are the operations that answer one stored record, with its kind and the member that holds it.
var storedAnswers = map[string]struct{ kind, member string }{
	"publishRun":            {"pulls", ""},
	"addCounterexample":     {"examples", "counterexample"},
	"archiveEvaluationCase": {"evaluationCases", ""},
}

// synthetic reports whether a recorded answer holds a record the store's own contract refuses: some recorded
// requests started from records with only the members their test read, which no installation holds.
func synthetic(t *testing.T, op, body string) bool {
	stored, ok := storedAnswers[op]
	if !ok {
		return false
	}
	record := routereplay.Object(t, []byte(body))
	if stored.member != "" {
		member, _ := record.Get(stored.member)
		if record, ok = member.(*jsjson.Object); !ok {
			return false
		}
	}
	return cstore.Validate(stored.kind, jsjson.MustStringify(record)) != nil
}

// Every recorded successful request keeps the document's input, and its answer the document's answer.
func TestRecordedRequestsAndAnswersKeepTheDocument(t *testing.T) {
	t.Parallel()
	d := contract(t)
	reported := map[string]bool{}
	check := func(route, name, part, text string) {
		if err := d.schemas.Validate("operations/"+name, []byte(text)); err != nil && !reported[route+part] {
			reported[route+part] = true
			t.Errorf("%s: a recorded %s is not as documented: %v", route, part, err)
		}
	}
	for _, c := range routereplay.Load(t).Cases {
		op, ok := d.operations[c.Route]
		// The dashboard has gained measures since; the live answer is checked with the roles above.
		if !ok || c.Response.Status >= 300 || op.ID == "getDashboard" || synthetic(t, op.ID, c.Response.Body) {
			continue
		}
		answer, ok := op.Responses[strconv.Itoa(c.Response.Status)]
		if !ok {
			t.Errorf("%s answered %d, which the document does not state", c.Route, c.Response.Status)
			continue
		}
		if answer.Content["application/json"] != nil && c.Response.Body != "" {
			check(c.Route, op.ID+"."+strconv.Itoa(c.Response.Status), "answer", c.Response.Body)
		}
		if op.RequestBody != nil && c.Request.Payload != nil {
			check(c.Route, op.ID+".request", "request", *c.Request.Payload)
		}
	}
}

var named = regexp.MustCompile("`(GET|POST|PUT|PATCH|DELETE) (/[^` ]+|P(?:/[^` ]*)?)")

// SPEC.md names operations only by the document's paths, and names every one with which a person changes something.
func TestTheScreenSpecificationNamesTheDocumentsOperations(t *testing.T) {
	t.Parallel()
	raw, err := os.ReadFile(filepath.Join(apitest.Root(), "SPEC.md"))
	if err != nil {
		t.Fatal(err)
	}
	spoken := map[string]bool{}
	for _, match := range named.FindAllStringSubmatch(string(raw), -1) {
		path := match[2]
		if strings.HasPrefix(path, "P") {
			path = "/api/projects/{projectId}" + path[1:]
		}
		path, _, _ = strings.Cut(path, "?")
		spoken[match[1]+" "+pathParameter.ReplaceAllString(path, "{}")] = true
	}
	documented := map[string]bool{}
	for _, op := range contract(t).operations {
		name := op.method + " " + pathParameter.ReplaceAllString(op.path, "{}")
		documented[name] = true
		if op.method != http.MethodGet && !spoken[name] {
			t.Errorf("SPEC.md does not name %s", name)
		}
	}
	for _, name := range sortedKeys(spoken) {
		if !documented[name] {
			t.Errorf("SPEC.md names %s, which contracts/http/openapi.yaml does not have", name)
		}
	}
}
