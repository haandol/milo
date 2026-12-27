package app

import (
	"context"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/task"
)

func TestAuthenticatesControlBeforeAccessingObjectsAndKeepsPingAvailable(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work})
	token := strings.Repeat("a", 64)
	handler, err := NewHandler(h.runtime, HandlerOptions{BearerToken: token})
	if err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)
	response, err := http.Get(server.URL + "/ping")
	if err != nil {
		t.Fatal(err)
	}
	response.Body.Close()
	if response.StatusCode != 200 {
		t.Fatalf("ping %d", response.StatusCode)
	}
	for _, authorization := range []string{"", "Bearer " + strings.Repeat("b", 64)} {
		answer := post(t, server.URL, h.start, map[string]string{
			"Content-Type": "application/json", SessionHeader: sessionID, "Authorization": authorization,
		})
		if answer.status != 401 || !jsonEqual(answer.body, map[string]any{"version": 1, "error": "unauthenticated"}) {
			t.Fatalf("got %d %v", answer.status, answer.body)
		}
	}
	if inputs, _ := h.store.counts(); inputs != 0 || h.keyLoads.Load() != 0 {
		t.Fatal("an unauthenticated control reached objects or the model key")
	}
	answer := post(t, server.URL, h.start, map[string]string{
		"Content-Type": "application/json", SessionHeader: sessionID, "Authorization": "Bearer " + token,
	})
	if answer.status != 200 {
		t.Fatalf("authenticated start: %d", answer.status)
	}
	work.Release()
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded"})
}

func TestRefusesABearerTokenThatIsShortLongOrHasWhitespace(t *testing.T) {
	for _, token := range []string{strings.Repeat("a", 31), strings.Repeat("a", 1025), strings.Repeat("a", 31) + " ",
		strings.Repeat("a", 32) + " ", strings.Repeat("a", 32) + "\ufeff"} {
		if _, err := NewHandler(fakeService{}, HandlerOptions{BearerToken: token}); codeOf(err, "") != contract.InvalidInput {
			t.Fatalf("token %q: %v", token, err)
		}
	}
	for _, token := range []string{strings.Repeat("a", 32), strings.Repeat("é", 1024)} {
		if _, err := NewHandler(fakeService{}, HandlerOptions{BearerToken: token}); err != nil {
			t.Fatalf("token of %d characters: %v", len([]rune(token)), err)
		}
	}
}

// fakeService answers every control with what the test chose.
type fakeService struct {
	invoke func(contract.RuntimeControl, string) (any, error)
}

func (f fakeService) Invoke(control contract.RuntimeControl, session string) (any, error) {
	if f.invoke == nil {
		return map[string]any{"ok": true}, nil
	}
	return f.invoke(control, session)
}

func (fakeService) Ping() Ping { return Ping{Status: "Healthy", TimeOfLastUpdate: 1} }

func TestAnswersOnlyThePingAndInvocationRoutesWithTheContractsStatusCodes(t *testing.T) {
	var invoked atomic.Int32
	failure := error(nil)
	service := fakeService{invoke: func(contract.RuntimeControl, string) (any, error) {
		invoked.Add(1)
		return map[string]any{"ok": true}, failure
	}}
	handler, err := NewHandler(service, HandlerOptions{})
	if err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)
	probe := `{"version":1,"operation":"probe","expectedRevision":"` + revision + `"}`
	send := func(method, path, contentType, session, body string) (int, http.Header, string) {
		request, _ := http.NewRequest(method, server.URL+path, strings.NewReader(body))
		if contentType != "" {
			request.Header.Set("Content-Type", contentType)
		}
		if session != "" {
			request.Header.Set(SessionHeader, session)
		}
		response, err := http.DefaultClient.Do(request)
		if err != nil {
			t.Fatal(err)
		}
		defer response.Body.Close()
		data, _ := io.ReadAll(response.Body)
		return response.StatusCode, response.Header, string(data)
	}
	status, header, body := send(http.MethodGet, "/ping", "", "", "")
	if status != 200 || body != `{"status":"Healthy","time_of_last_update":1}` ||
		header.Get("Content-Type") != "application/json" || header.Get("Cache-Control") != "no-store" {
		t.Fatalf("ping %d %v %s", status, header, body)
	}
	for _, route := range [][2]string{
		{http.MethodGet, "/ping?x=1"}, {http.MethodHead, "/ping"}, {http.MethodPost, "/ping"},
		{http.MethodGet, "/invocations"}, {http.MethodPost, "/invocations?x=1"}, {http.MethodPost, "/other"},
	} {
		status, _, body := send(route[0], route[1], "application/json", sessionID, probe)
		if status != 404 || (route[0] != http.MethodHead && body != `{"version":1,"error":"not_found"}`) {
			t.Fatalf("%v: %d %s", route, status, body)
		}
	}
	invalid := []struct{ contentType, session, body string }{
		{"text/plain", sessionID, probe},
		{"", sessionID, probe},
		{"application/json", "", probe},
		{"application/json", sessionID, "{"},
		{"application/json", sessionID, probe + "x"},
		{"application/json", sessionID, "\xff" + probe},
		{"application/json", sessionID, `{"version":1,"operation":"probe","expectedRevision":"` + revision + `","x":1}`},
		{"application/json", sessionID, `{"version":1,"operation":"probe","expectedRevision":"` + revision + `","pad":"` + strings.Repeat("x", ControlMaxBytes) + `"}`},
	}
	for _, c := range invalid {
		status, _, body := send(http.MethodPost, "/invocations", c.contentType, c.session, c.body)
		if status != 400 || body != `{"version":1,"error":"invalid_input"}` {
			t.Fatalf("%q %q: %d %s", c.contentType, c.session, status, body)
		}
	}
	if invoked.Load() != 0 {
		t.Fatal("an invalid control was invoked")
	}
	// The media type is read without its parameters and case, and a leading byte order mark is dropped.
	for _, c := range []struct{ contentType, body string }{
		{"Application/JSON; charset=utf-8", probe},
		{"application/json", "\ufeff" + probe},
	} {
		if status, _, body := send(http.MethodPost, "/invocations", c.contentType, sessionID, c.body); status != 200 || body != `{"ok":true}` {
			t.Fatalf("%q: %d %s", c.contentType, status, body)
		}
	}
	for code, want := range map[contract.RuntimeError]int{
		contract.InvalidInput: 400, contract.RuntimeErrorNotFound: 404, contract.Conflict: 409, contract.RuntimeErrorNotReady: 409,
		contract.RuntimeErrorOutcomeUnknown: 409, contract.ToolUnavailable: 503, contract.RuntimeErrorCancelled: 503,
		contract.RuntimeErrorBudgetExhausted: 503, contract.ProviderUnavailable: 503, contract.InternalError: 503,
	} {
		failure = &Error{Code: code}
		status, _, body := send(http.MethodPost, "/invocations", "application/json", sessionID, probe)
		if status != want || body != `{"version":1,"error":"`+string(code)+`"}` {
			t.Fatalf("%s: %d %s", code, status, body)
		}
	}
	// A failure that is not the runtime's own never reaches the caller: it is an internal error.
	failure = errors.New("provider said: secret detail")
	if status, _, body := send(http.MethodPost, "/invocations", "application/json", sessionID, probe); status != 503 ||
		body != `{"version":1,"error":"internal_error"}` {
		t.Fatalf("raw failure: %d %s", status, body)
	}
}

func TestUsesOnlyTheExplicitHTTPStoreOriginBucketAndExactJobPaths(t *testing.T) {
	work := newFixtureTask(t)
	h := fixture(t, fixtureOptions{task: work, developmentBucket: "milo-private"})
	if codeOf(objects.ValidateGrants(h.start, objects.Options{}), "") != contract.InvalidInput {
		t.Fatal("a development grant passed without the development store")
	}
	store := objects.Options{DevelopmentObjectStore: &objects.DevelopmentObjectStore{Origin: h.origin, Bucket: "milo-private"}}
	if err := objects.ValidateGrants(h.start, store); err != nil {
		t.Fatal(err)
	}
	other := h.start
	other.Input.URL = h.origin + "/other/jobs/work-001/input.json"
	if objects.ValidateGrants(other, store) == nil {
		t.Fatal("another path passed")
	}
	if objects.ValidateGrants(h.start, objects.Options{
		DevelopmentObjectStore: &objects.DevelopmentObjectStore{Origin: "http://other-objects:9000", Bucket: "milo-private"},
	}) == nil {
		t.Fatal("another store passed")
	}
	h.call(h.start)
	work.Release()
	expectMatch(t, h.settled(), map[string]any{"state": "succeeded", "upload": map[string]any{"confirmed": true}})
	if _, outputs := h.store.counts(); outputs != 1 {
		t.Fatalf("output requests %d", outputs)
	}
}

func TestValidatesJSONModelSecretsPreservesExpectedModelIdentityAndReportsEmptySetupAsNotReady(t *testing.T) {
	key, err := gateway.ParseModelSecret(`{"apiKey":"test-key","model":"fixture-model"}`, "fixture-model")
	if err != nil || key != "test-key" {
		t.Fatalf("key %q, %v", key, err)
	}
	for _, value := range []string{"", "{}", `{"apiKey":"","model":"fixture-model"}`,
		`{"apiKey":"test-key","model":"other-model"}`, "test-key"} {
		if _, err := gateway.ParseModelSecret(value, "fixture-model"); codeOf(err, "") != contract.RuntimeErrorNotReady {
			t.Fatalf("%q: %v", value, err)
		}
	}
	path := filepath.Join(t.TempDir(), "model-secret.json")
	if err := os.WriteFile(path, []byte(`{"apiKey":"","model":"fixture-model"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	load := gateway.ModelSecretFileLoader(path, "fixture-model")
	if _, err := load(t.Context()); codeOf(err, "") != contract.RuntimeErrorNotReady {
		t.Fatalf("empty key: %v", err)
	}
	if err := os.WriteFile(path, []byte(`{"apiKey":"configured-test-key","model":"fixture-model"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if key, err := load(t.Context()); err != nil || key != "configured-test-key" {
		t.Fatalf("key %q, %v", key, err)
	}
}

func TestSeparatesLocalRuntimeSessionsAndReportsAnUnconfiguredModelWithoutReadingASecret(t *testing.T) {
	var loads atomic.Int32
	host, err := NewDevelopmentHost(DevelopmentOptions{
		Mode:        DevelopmentMode,
		Revision:    revision,
		Model:       "",
		ObjectStore: objects.DevelopmentObjectStore{Origin: "http://objects:9000", Bucket: "milo-private"},
		StateRoot:   t.TempDir(),
		LoadModelKey: func(context.Context) (string, error) {
			loads.Add(1)
			return "must-not-read", nil
		},
		Worker: []string{"/nonexistent/worker"},
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(host.Close)
	probe := contract.RuntimeControl{Version: 1, Operation: contract.Probe, ExpectedRevision: revision}
	for _, session := range []string{sessionID, sessionID + "-second"} {
		answer, err := host.Invoke(probe, session)
		if err != nil {
			t.Fatal(err)
		}
		expectMatch(t, answer, map[string]any{
			"model": "", "error": "not_ready", "readiness": map[string]any{"modelConfigured": false},
		})
	}
	if loads.Load() != 0 {
		t.Fatal("the model secret was read")
	}
	if _, err := host.Invoke(probe, "../invalid"); codeOf(err, "") != contract.InvalidInput {
		t.Fatalf("invalid session: %v", err)
	}
	// Each session keeps its own journal under the state root.
	entries, err := os.ReadDir(filepath.Join(host.options.StateRoot, "sessions"))
	if err != nil || len(entries) != 2 {
		t.Fatalf("session journals %v, %v", entries, err)
	}
}

// The build rounds of one request share a session, so the local host must run the next one after the last ended.
func TestRunsASessionsNextJobOnlyAfterItsLastOneIsConfirmedFinished(t *testing.T) {
	for _, test := range []struct {
		name       string
		unresolved bool
	}{{"finished", false}, {"outcome unknown", true}} {
		t.Run(test.name, func(t *testing.T) {
			h := fixture(t, fixtureOptions{developmentBucket: "milo-private", ambiguousUpload: test.unresolved})
			var tasks []*fixtureTask
			host, err := NewDevelopmentHost(DevelopmentOptions{
				Mode: DevelopmentMode, Revision: revision, Model: "fixture-model",
				ObjectStore: *h.grants.DevelopmentObjectStore, StateRoot: t.TempDir(),
				LoadModelKey: h.loadModel, ModelEndpoint: h.origin + "/v1/", AllowLocalTestURLs: true,
				CreateTask: func() task.Task {
					work := newFixtureTask(t)
					tasks = append(tasks, work)
					return work
				},
			})
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(host.Close)
			settled := func(start contract.RuntimeStart) contract.RuntimeObservation {
				t.Helper()
				var last contract.RuntimeObservation
				waitFor(t, func() bool {
					answer, err := host.Invoke(contract.RuntimeControl{
						Version: 1, Operation: contract.Status, ExpectedRevision: revision,
						WorkID: &start.WorkID, InputDigest: &start.Input.Sha256,
					}, sessionID)
					if err != nil {
						t.Fatal(err)
					}
					last = answer.(contract.RuntimeObservation)
					return terminal[last.State]
				})
				return last
			}
			next := h.start
			next.WorkID = "work-002"
			next.Input.URL = strings.Replace(next.Input.URL, "work-001", "work-002", 1)
			next.Output.Fields = contract.Record[string]{
				{Key: "key", Value: "jobs/work-002/output.json"},
				{Key: "Policy", Value: policy(t, next.Output.ExpiresAt,
					map[string]any{"key": "jobs/work-002/output.json"},
					[]any{"content-length-range", 0, 1_000_000}, map[string]any{"bucket": "milo-private"})},
			}
			if _, err := host.Invoke(startControl(h.start), sessionID); err != nil {
				t.Fatal(err)
			}
			// A job that still runs keeps its session.
			if _, err := host.Invoke(startControl(next), sessionID); codeOf(err, "") != contract.Conflict {
				t.Fatalf("a start beside running work: %v", err)
			}
			tasks[0].Release()
			first := settled(h.start)
			// The finished job's own start is answered from its record, and an altered one is refused.
			if answer, err := host.Invoke(startControl(h.start), sessionID); err != nil || !jsonEqual(answer, first) {
				t.Fatalf("the same start again: %v, %v", answer, err)
			}
			altered := h.start
			altered.Output.MaxBytes--
			if _, err := host.Invoke(startControl(altered), sessionID); codeOf(err, "") != contract.Conflict {
				t.Fatalf("an altered start: %v", err)
			}
			_, err = host.Invoke(startControl(next), sessionID)
			if test.unresolved {
				if codeOf(err, "") != contract.Conflict || len(tasks) != 1 {
					t.Fatalf("a start after an unknown outcome: %v, %d tasks", err, len(tasks))
				}
				return
			}
			if err != nil {
				t.Fatalf("the session's next job: %v", err)
			}
			tasks[1].Release()
			if second := settled(next); second.State != contract.Succeeded || second.WorkID != "work-002" {
				t.Fatalf("the next job ended %+v", second)
			}
			if len(tasks[0].Inputs()) != 1 || len(tasks[1].Inputs()) != 1 {
				t.Fatalf("rounds run: %d and %d", len(tasks[0].Inputs()), len(tasks[1].Inputs()))
			}
		})
	}
}

func TestAcceptsOnlyTheExplicitDevelopmentModeAndAPlainHTTPStoreOrigin(t *testing.T) {
	valid := DevelopmentOptions{
		Mode: DevelopmentMode, Revision: revision, StateRoot: t.TempDir(),
		ObjectStore: objects.DevelopmentObjectStore{Origin: "http://objects:9000", Bucket: "milo-private"},
	}
	if _, err := NewDevelopmentHost(valid); err != nil {
		t.Fatal(err)
	}
	for _, change := range []func(*DevelopmentOptions){
		func(o *DevelopmentOptions) { o.Mode = "production" },
		func(o *DevelopmentOptions) { o.ObjectStore.Origin = "https://objects:9000" },
		func(o *DevelopmentOptions) { o.ObjectStore.Origin = "http://objects:9000/" },
		func(o *DevelopmentOptions) { o.ObjectStore.Origin = "http://user:pass@objects:9000" },
		func(o *DevelopmentOptions) { o.ObjectStore.Origin = "HTTP://OBJECTS:9000" },
		func(o *DevelopmentOptions) { o.ObjectStore.Origin = "objects:9000" },
	} {
		options := valid
		change(&options)
		if _, err := NewDevelopmentHost(options); codeOf(err, "") != contract.InvalidInput {
			t.Fatalf("%+v: %v", options, err)
		}
	}
}
