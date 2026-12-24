package runsroutes_test

import (
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/api/routes/routetest"
	"github.com/haandol/milo/server/internal/jsjson"
)

// uiRun is a new run of the project, the id given, that shows the UI test report by its id and the round it
// judged (none with an empty id): a copy of the project's baseline run.
func uiRun(t *testing.T, fx *routetest.Fixture, projectID, runID, reportID string, round float64) string {
	t.Helper()
	created := fx.Call("/projects/"+projectID+"/runs", "POST", jsjson.Obj("kind", "baseline"), "").Expect(200, "").Object()
	baselineID, _ := created.String("id")
	run := fx.Record("runs", baselineID).Clone().Set("id", runID).Set("revision", 0.0)
	if reportID != "" {
		run.Set("uiTestReport", jsjson.Obj("reportId", reportID, "round", round, "planRevision", 1.0, "status", "ran",
			"skipReason", nil, "scenarios", []any{jsjson.Obj("scenarioId", "lookup", "base", "passed", "candidate", "failed",
				"screenshots", 1.0)}, "refused", 0.0))
	}
	fx.Put("runs", run)
	return runID
}

// uiReport records a UI test report of the run's evaluation that judged the round.
func uiReport(fx *routetest.Fixture, projectID, id, runID string, round float64) {
	step := jsjson.Obj("phase", "test", "status", "failed", "durationMs", 10.0, "failure", "mismatch", "observed", "<b>x</b>",
		"screen", jsjson.Obj("status", "captured", "screenId", "ui-capture", "path", "/orders"))
	ran := jsjson.Obj("status", "failed", "reason", nil, "steps", []any{step})
	fx.Put("uiTestReports", jsjson.Obj("id", id, "projectId", projectID, "revision", 0.0, "createdAt", 1.0, "updatedAt", 1.0,
		"runId", runID, "round", round, "planRevision", 1.0, "status", "ran", "skipReason", nil, "sides", nil,
		"tests", []any{jsjson.Obj("scenarioId", "lookup", "steps", []any{jsjson.Obj("action", "goto", "route", "/orders")})},
		"refused", []any{}, "results", []any{jsjson.Obj("scenarioId", "lookup", "base", ran, "candidate", ran)}))
}

// uiScreen records a capture of the run, a UI test's when reportID is set, a preview's otherwise.
func uiScreen(fx *routetest.Fixture, projectID, id, runID, reportID string) {
	screen := jsjson.Obj("id", id, "projectId", projectID, "revision", 0.0, "createdAt", 1.0, "updatedAt", 1.0, "runId", runID,
		"round", 1.0, "route", "/orders", "side", "candidate", "digest", "d-"+id, "png", "png-"+id)
	if reportID != "" {
		screen.Set("uiReportId", reportID)
	}
	fx.Put("screens", screen)
}

// A project member reads the UI test report a run shows, without images, and each of its captures by id; a
// report of another round than the run shows, a capture of another run or of a preview, and a run of another
// project read as none, and a person who is no member reads nothing.
func TestMembersReadARunsUITestReportAndItsCapturesOnly(t *testing.T) {
	t.Parallel()
	fx := routetest.New(t, routetest.Options{})
	project := fx.CreateProject("Test project", "team/repository")
	projectID, _ := project.String("id")
	other := fx.CreateProject("Other project", "team/other")
	otherID, _ := other.String("id")
	viewer := fx.AddUser("viewer")
	fx.Call("/projects/"+projectID+"/members/"+viewer.ID, "PUT", jsjson.Obj("role", "viewer"), "").Expect(200, "")
	fx.AddUser("stranger")

	shown := uiRun(t, fx, projectID, "run-shown", "report-current", 2)
	uiReport(fx, projectID, "report-current", shown, 2)
	stale := uiRun(t, fx, projectID, "run-stale", "report-earlier", 2)
	uiReport(fx, projectID, "report-earlier", stale, 1)
	foreign := uiRun(t, fx, otherID, "run-foreign", "report-current", 2)
	noneID := uiRun(t, fx, projectID, "run-none", "", 0)
	uiScreen(fx, projectID, "ui-capture", shown, "report-current")
	uiScreen(fx, projectID, "preview-capture", shown, "")
	uiScreen(fx, projectID, "other-run-capture", stale, "report-earlier")

	reportOf := func(runID string) string {
		got := fx.Call("/projects/"+projectID+"/runs/"+runID+"/ui-tests", "GET", nil, "test-viewer-token").Expect(200, "").Object()
		value, _ := got.Get("report")
		if value == nil {
			return "null"
		}
		id, _ := value.(*jsjson.Object).String("id")
		return id
	}
	if got := reportOf(shown); got != "report-current" {
		t.Errorf("the run's report: %s", got)
	}
	answer := fx.Call("/projects/"+projectID+"/runs/"+shown+"/ui-tests", "GET", nil, "test-viewer-token").Expect(200, "")
	if body := string(answer.Body); !strings.Contains(body, `"observed":"<b>x</b>"`) || strings.Contains(body, "png-") {
		t.Errorf("the report answered %s", body)
	}
	if got := reportOf(stale); got != "null" {
		t.Errorf("a report of another round: %s", got)
	}
	if got := reportOf(noneID); got != "null" {
		t.Errorf("a run without a report: %s", got)
	}

	pngOf := func(runID, screenID string) any {
		got := fx.Call("/projects/"+projectID+"/runs/"+runID+"/ui-tests/screens/"+screenID, "GET", nil, "test-viewer-token").
			Expect(200, "").Object()
		if id, _ := got.String("screenId"); id != screenID {
			t.Errorf("answered screen %q, want %q", id, screenID)
		}
		png, _ := got.Get("png")
		return png
	}
	if got := pngOf(shown, "ui-capture"); got != "png-ui-capture" {
		t.Errorf("the run's capture: %v", got)
	}
	for _, c := range []struct{ name, run, screen string }{
		{"a preview capture", shown, "preview-capture"},
		{"another run's capture", shown, "other-run-capture"},
		{"a capture of none", shown, "missing"},
		{"the capture through another run", stale, "ui-capture"},
	} {
		if got := pngOf(c.run, c.screen); got != nil {
			t.Errorf("%s: %v", c.name, got)
		}
	}
	fx.Call("/projects/"+projectID+"/runs/"+foreign+"/ui-tests", "GET", nil, "").Expect(404, "not_found")
	fx.Call("/projects/"+projectID+"/runs/"+foreign+"/ui-tests/screens/ui-capture", "GET", nil, "").Expect(404, "not_found")
	fx.Call("/projects/"+projectID+"/runs/"+shown+"/ui-tests", "GET", nil, "test-stranger-token").Expect(403, "forbidden")
	fx.Call("/projects/"+projectID+"/runs/"+shown+"/ui-tests/screens/ui-capture", "GET", nil, "test-stranger-token").Expect(403, "forbidden")
}
