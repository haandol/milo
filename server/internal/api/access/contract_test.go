package access

import (
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/contract/httpauth"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Every authentication route answers with the body its document of the HTTP contract (contracts/http/auth)
// states, in each of its outcomes that has a body: the local and the Cognito sign-in, a person and the
// installation agent.
func TestEveryRouteAnswersAsItsContractDocumentStates(t *testing.T) {
	local := newFixture(t, setup{})
	cognito := newFixture(t, setup{cognito: true, agent: true})
	signed := local.inject("POST", "/api/session", map[string]string{"content-type": "application/json"}, `{"token":"`+adminToken+`"}`)
	cookie := map[string]string{"cookie": strings.Split(signed.Cookies[0], ";")[0], "origin": webOrigin}
	bearer := map[string]string{"authorization": "Bearer " + adminToken}
	// The browser login and its callback answer with redirects, which have no body.
	login := cognito.inject("GET", "/api/auth/login", nil, "")
	callback := cognito.signIn(jsjson.Obj("sub", "person-subject", "email", "person@example.test"))
	if login.Status != 302 || len(login.Body) != 0 || callback.Status != 302 || len(callback.Body) != 0 {
		t.Fatalf("login %d %s, callback %d %s", login.Status, login.Body, callback.Status, callback.Body)
	}
	person := map[string]string{"cookie": strings.Split(callback.Cookies[0], ";")[0]}
	agent := cognito.agent("/session", "GET", nil, agentToken(nil), nil)
	// The agent is a user of the installation now, with its optional agent field.
	users := cognito.inject("GET", "/api/users", map[string]string{"authorization": "Bearer " + adminToken}, "")
	answers := []struct {
		name, document string
		result         httpapp.Result
	}{
		{"GET /health", "healthResponse", local.inject("GET", "/health", nil, "")},
		{"GET /api/auth/config (local)", "authConfigResponse", local.inject("GET", "/api/auth/config", nil, "")},
		{"GET /api/auth/config (Cognito)", "authConfigResponse", cognito.inject("GET", "/api/auth/config", nil, "")},
		{"POST /api/session", "sessionResponse", signed},
		{"GET /api/session (local)", "sessionResponse", local.inject("GET", "/api/session", cookie, "")},
		{"GET /api/session (Cognito)", "sessionResponse", cognito.inject("GET", "/api/session", person, "")},
		{"GET /api/session (agent)", "sessionResponse", agent},
		{"GET /api/users (local)", "usersResponse", local.inject("GET", "/api/users", bearer, "")},
		{"GET /api/users (Cognito)", "usersResponse", users},
		{"DELETE /api/session", "sessionEndResponse", local.inject("DELETE", "/api/session", cookie, "")},
		{"DELETE /api/session (none)", "sessionEndResponse", local.inject("DELETE", "/api/session", nil, "")},
	}
	covered := []string{"authCallbackQuery", "sessionRequest"}
	for _, answer := range answers {
		if answer.result.Status != 200 {
			t.Errorf("%s: %d %s", answer.name, answer.result.Status, answer.result.Body)
			continue
		}
		if err := httpauth.Validate(answer.document, answer.result.Body); err != nil {
			t.Errorf("%s answers what %s refuses: %v", answer.name, answer.document, err)
		}
		covered = append(covered, answer.document)
	}
	if !strings.Contains(string(users.Body), `"agent":true`) {
		t.Fatal("the users answer has no agent")
	}
	// Every document of the contract is checked here: a response document by an answer, a request one by the
	// route tests.
	for _, name := range httpauth.Names() {
		if !slices.Contains(covered, name) {
			t.Errorf("no route answer is checked against %s", name)
		}
	}
}
