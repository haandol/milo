package projectshandler

import (
	"testing"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/projects/handler/replaytest"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// An administrator's own revision is judged by the same candidate rule as a repository definition: a UI test
// without the preview that starts its app is invalid input and stores nothing, the active profile staying, and
// with the preview the same revision is stored as a candidate holding the UI test.
func TestARevisionRefusesAUITestWithoutThePreview(t *testing.T) {
	t.Parallel()
	f := servicesFixture(t)
	c := succeeded(t, f, "revise")
	w := replaytest.Start(t, f, c, c.Source)
	args := replaytest.Object(t, c.Args)
	actorValue, _ := args.Get("actor")
	actor := replaytest.Actor(t, actorValue)
	project, _ := args.String("projectId")
	expected, _ := args.Number("expected")
	recorded, _ := args.Get("input")
	revision := func(factory string) *jsjson.Object {
		t.Helper()
		input, err := jsjson.ParseBytes(jsjson.MustStringify(recorded))
		if err != nil {
			t.Fatal(err)
		}
		settings, err := jsjson.ParseBytes([]byte(factory))
		if err != nil {
			t.Fatal(err)
		}
		// No parent's settings to carry over: the revision's own factory settings are the candidate's.
		return input.(*jsjson.Object).Clone().Set("parentId", nil).Set("factory", settings)
	}
	const uiTest = `"uiTest":{"accounts":{"member":{"username":"member@example.test","password":"local-only-pass"}},` +
		`"login":{"route":"/login","username":{"by":"name","name":"Email"},"password":{"by":"name","name":"Password"},` +
		`"submit":{"by":"role","role":"button","name":"Sign in"}}}`
	before := w.Records(t)
	active := typed[cstore.Project](t, "projects", mustGet(t, w, project)).ProfileID
	if _, err := projectsOf(w).Revise(t.Context(), actor, project, revision("{"+uiTest+"}"), int64(expected)); replaytest.Code(err) != domain.InvalidInput {
		t.Fatalf("failure = %v, want invalid input", err)
	}
	sameRecords(t, w.Records(t), before)
	raw, err := projectsOf(w).Revise(t.Context(), actor, project,
		revision(`{"preview":{"command":["node","app.mjs"],"port":4100,"routes":["/login"]},`+uiTest+"}"), int64(expected))
	if err != nil {
		t.Fatal(err)
	}
	stored := typed[cstore.Profile](t, "profiles", raw)
	if stored.Factory == nil || stored.Factory.UITest == nil || stored.Factory.UITest.Login == nil {
		t.Fatalf("stored factory %+v", stored.Factory)
	}
	if after := typed[cstore.Project](t, "projects", mustGet(t, w, project)).ProfileID; after != active {
		t.Fatalf("the revision became active: %s", after)
	}
	if _, issues := profilehandler.ParseCandidate(revision("{" + uiTest + "}")); len(issues) != 1 ||
		issues[0] != (profilehandler.CandidateIssue{Path: "factory.uiTest", Message: profilehandler.CandidateUITestWithoutPreview}) {
		t.Fatalf("issues %v", issues)
	}
}
