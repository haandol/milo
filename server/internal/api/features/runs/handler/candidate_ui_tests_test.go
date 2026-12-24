package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"
	"testing"

	runsdomain "github.com/haandol/milo/server/internal/api/features/runs/domain"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// The UI test account the tests' profiles declare, and its local fixture values.
const (
	uiAccount  = "member"
	uiUsername = "member@example.test"
	uiPassword = "local-pass-7Qz"
)

// Two captures' PNG digests and bytes, base64.
var (
	uiBaseShot      = strings.Repeat("a", 64)
	uiCandidateShot = strings.Repeat("b", 64)
)

// recordedRun is the run of a recorded call as one of its states holds it (before or after).
func recordedRun(item *jsjson.Object, state string) *jsjson.Object {
	body := byKindAndID(recordedState(at(item, state)))["runs"][text(item, "args", "id")]
	if body == "" {
		return nil
	}
	value, _ := jsjson.Parse(body)
	object, _ := value.(*jsjson.Object)
	return object
}

// recordedCalls are the recorded successful calls of the kind that started from records inside the contract
// and match.
func recordedCalls(t *testing.T, call string, matches func(item *jsjson.Object) bool) []*jsjson.Object {
	t.Helper()
	var found []*jsjson.Object
	for _, value := range items(at(candidateCalls(), "cases")) {
		item := value.(*jsjson.Object)
		if text(item, "call") == call && at(item, "failure") == nil && outsideContract(item) == "" && matches(item) {
			found = append(found, item)
		}
	}
	if len(found) == 0 {
		t.Fatalf("no recorded %s", call)
	}
	return found
}

// An evaluation's result as recorded.
func evaluationResult(item *jsjson.Object) *jsjson.Object {
	return at(item, "args", "result").(*jsjson.Object)
}

// judgedEvaluation is the first recorded evaluation of a change run that is no benchmark replay and whose
// profile declares no factory settings, with a bound assessment and the stall and outcome asked for.
func judgedEvaluation(t *testing.T, stalled bool, stage string) *jsjson.Object {
	t.Helper()
	return recordedCalls(t, "acceptEvaluation", func(item *jsjson.Object) bool {
		result := evaluationResult(item)
		before, after := recordedRun(item, "before"), recordedRun(item, "after")
		return before != nil && after != nil && jsjson.Truthy(member(result, "businessAssessment")) &&
			jsjson.Truthy(member(result, "stalled")) == stalled && text(after, "stage") == stage &&
			nullish(member(before, "benchmark")) && nullish(field(before, "profile", "factory")) &&
			len(items(member(before, "attempts"))) > 0
	})[0]
}

// scenarioOf is the scenario of a recorded evaluation's first receipt.
func scenarioOf(item *jsjson.Object) string {
	return text(items(field(evaluationResult(item), "businessAssessment", "receipts"))[0], "scenarioId")
}

// planRevisionOf is the plan revision a recorded evaluation judged.
func planRevisionOf(item *jsjson.Object) float64 {
	revision, _ := field(evaluationResult(item), "businessAssessment", "planRevision").(float64)
	return revision
}

// withUITest is a recorded run's edit that declares the UI test account on the run's profile.
func withUITest(item *jsjson.Object) func(kind string, record *jsjson.Object) {
	id := text(item, "args", "id")
	return func(kind string, record *jsjson.Object) {
		if kind != "runs" || text(record, "id") != id {
			return
		}
		profile := member(record, "profile").(*jsjson.Object)
		record.Set("profile", profile.Clone().Set("factory", jsjson.Obj("uiTest", jsjson.Obj("seed", []any{"node", "seed.mjs"},
			"accounts", jsjson.Obj(uiAccount, jsjson.Obj("username", uiUsername, "password", uiPassword))))))
	}
}

// uiTestOf is a UI test of the scenario, as an evaluator writes it, labelled label.
func uiTestOf(scenario, label string) *jsjson.Object {
	return jsjson.Obj("scenarioId", scenario, "account", uiAccount, "steps", []any{
		jsjson.Obj("action", "goto", "route", "/orders"),
		jsjson.Obj("action", "expect", "assert", jsjson.Obj("kind", "text", "text", "Orders")),
		jsjson.Obj("action", "screenshot", "label", label),
	})
}

// uiStep is one step's result as the runner reports it.
func uiStep(phase, status string, failure, observed, screen any) *jsjson.Object {
	return jsjson.Obj("phase", phase, "status", status, "durationMs", 12.0, "failure", failure, "observed", observed, "screen", screen)
}

// uiShot is a captured screen of a step.
func uiShot(digest, path string) *jsjson.Object {
	return jsjson.Obj("status", "captured", "digest", digest, "path", path)
}

// uiSide is one side's start as the runner reports it, with its log.
func uiSide(log string) *jsjson.Object {
	return jsjson.Obj("ran", true, "reason", nil, "preparation", jsjson.Obj("status", "passed", "durationMs", 40.0), "log", log,
		"browser", "Chrome/156.0.8078.149")
}

// ranUIReport is a UI test report of the plan revision whose test of the scenario ran on both sides: it passes on
// the base and fails on the candidate when candidateFails, each side with a capture of its own, and a second
// file is refused. observed is what the candidate's failed step reports the page showed; log is each side's.
func ranUIReport(revision float64, scenario string, candidateFails bool, observed, log string) *jsjson.Object {
	base := jsjson.Obj("status", "passed", "reason", nil, "steps", []any{
		uiStep("login", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, uiShot(uiBaseShot, "/orders")),
	})
	candidate := jsjson.Obj("status", "passed", "reason", nil, "steps", []any{
		uiStep("login", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, nil),
		uiStep("test", "passed", nil, nil, uiShot(uiCandidateShot, "/orders")),
	})
	if candidateFails {
		candidate = jsjson.Obj("status", "failed", "reason", nil, "steps", []any{
			uiStep("login", "passed", nil, nil, nil),
			uiStep("test", "passed", nil, nil, nil),
			uiStep("test", "failed", "mismatch", observed, uiShot(uiCandidateShot, "/orders/"+uiUsername)),
			uiStep("test", "skipped", nil, nil, nil),
		})
	}
	return jsjson.Obj("planRevision", revision, "status", "ran", "skipReason", nil,
		"sides", jsjson.Obj("base", uiSide(log), "candidate", uiSide(log)),
		"tests", []any{uiTestOf(scenario, "orders")},
		"refused", []any{jsjson.Obj("file", ".milo-evaluation/ui/extra.json", "scenarioId", nil, "reason", "malformed")},
		"results", []any{jsjson.Obj("scenarioId", scenario, "digest", "fingerprint", "base", base, "candidate", candidate)},
		"screens", []any{jsjson.Obj("digest", uiBaseShot, "png", "iVBORw0KGgoA"), jsjson.Obj("digest", uiCandidateShot, "png", "iVBORw0KGgoB")})
}

// skippedUIReport is a UI test report of the plan revision that ran no test, for the reason, with the tests written.
func skippedUIReport(revision float64, reason string, tests []any) *jsjson.Object {
	return jsjson.Obj("planRevision", revision, "status", "skipped", "skipReason", reason, "sides", nil, "tests", tests,
		"refused", []any{}, "results", []any{}, "screens", []any{})
}

// evaluated is the recorded evaluation's result with the UI test report (none for nil).
func evaluated(item *jsjson.Object, report *jsjson.Object) *jsjson.Object {
	result := evaluationResult(item).Clone()
	if report != nil {
		result.Set("uiReport", report)
	}
	return result
}

// acceptEvaluation makes the recorded evaluation on the replay's service with the result.
func (r *candidateReplay) acceptEvaluation(t *testing.T, item, result *jsjson.Object) error {
	t.Helper()
	args := at(item, "args").(*jsjson.Object)
	var snapshot rt.RuntimeSnapshot
	if err := json.Unmarshal([]byte(recordText(at(args, "snapshot"))), &snapshot); err != nil {
		t.Fatal(err)
	}
	return r.results.AcceptEvaluation(t.Context(), text(args, "id"), result, snapshot)
}

// storedRun is the run of the recorded call as the replay's store holds it.
func (r *candidateReplay) storedRun(t *testing.T, item *jsjson.Object) *jsjson.Object {
	t.Helper()
	value, _ := jsjson.Parse(r.records(t)["runs"][text(item, "args", "id")])
	return value.(*jsjson.Object)
}

// storedKind is every record of the kind the replay's store holds, each as a JSON object.
func (r *candidateReplay) storedKind(t *testing.T, kind store.Kind) []*jsjson.Object {
	t.Helper()
	raws, err := r.store.List(t.Context(), kind, nil)
	if err != nil {
		t.Fatal(err)
	}
	out := make([]*jsjson.Object, len(raws))
	for i, raw := range raws {
		value, _ := jsjson.ParseBytes(raw)
		out[i] = value.(*jsjson.Object)
	}
	return out
}

// presentJSON is a JSON value's text, "absent" for none.
func presentJSON(value any) string {
	if _, absent := value.(jsjson.Undefined); absent {
		return "absent"
	}
	return asJSON(value)
}

// withoutUITests is a run's record without its fixed UI tests and UI test report.
func withoutUITests(run *jsjson.Object) string {
	kept := run.Clone()
	kept.Delete("evaluationUiTests")
	kept.Delete("uiTestReport")
	return asJSON(kept)
}

// Whatever an evaluation's UI test report holds — none, a candidate that failed its UI test, tests that were not
// run — the same probes and receipts give the run the same business verification, attempts, evaluation, status,
// stage, phase, reason and everything else, and the request the same state: a passing evaluation, one whose
// scenario failed and one whose judge stalled.
func TestUIReportsNeverChangeWhatFollowsAnEvaluation(t *testing.T) {
	t.Parallel()
	for _, outcome := range []struct {
		name, stage, skip string
		stalled           bool
	}{
		{"passed", "checks_passed", "no_tests", false},
		{"scenario failed", "repairing", "scenario_failed", false},
		{"judge stalled", "repairing", "not_run", true},
	} {
		t.Run(outcome.name, func(t *testing.T) {
			t.Parallel()
			item := judgedEvaluation(t, outcome.stalled, outcome.stage)
			revision, scenario := planRevisionOf(item), scenarioOf(item)
			reports := map[string]*jsjson.Object{
				"none":             nil,
				"candidate failed": ranUIReport(revision, scenario, true, "Orders missing", "seeded"),
				"both passed":      ranUIReport(revision, scenario, false, "", "seeded"),
				"not run":          skippedUIReport(revision, outcome.skip, []any{uiTestOf(scenario, "orders")}),
			}
			var want map[string]string
			for _, name := range []string{"none", "candidate failed", "both passed", "not run"} {
				r := newCandidateReplay(t, item, withUITest(item))
				if err := r.acceptEvaluation(t, item, evaluated(item, reports[name])); err != nil {
					t.Fatalf("%s: %v", name, err)
				}
				got := map[string]string{}
				for kind, records := range r.records(t) {
					for id, body := range records {
						if kind == "screens" && strings.Contains(body, `"uiReportId"`) {
							continue
						}
						if kind == "runs" && id == text(item, "args", "id") {
							value, _ := jsjson.Parse(body)
							body = withoutUITests(value.(*jsjson.Object))
						}
						got[kind+" "+id] = body
					}
				}
				if want == nil {
					want = got
					run, _ := jsjson.Parse(got["runs "+text(item, "args", "id")])
					if stage := text(run, "stage"); stage != outcome.stage {
						t.Fatalf("the evaluation ended at %s, want %s", stage, outcome.stage)
					}
					continue
				}
				for key, body := range want {
					if got[key] != body {
						t.Errorf("%s: %s\n%s\nwant\n%s", name, key, got[key], body)
					}
				}
				if len(got) != len(want) {
					t.Errorf("%s: %d records, want %d", name, len(got), len(want))
				}
			}
		})
	}
}

// An evaluation's UI test report is kept as a record of its own for the round it judged: its steps name its
// captures, which are screen records of the run, each once, on the side that showed it; markup the page showed is
// kept as text and a project secret in it is redacted. The run carries the summary of it, with the round, the
// plan revision, each scenario's outcome on both sides, the captures kept and the files refused.
func TestAnEvaluationKeepsItsUIReportWithItsCaptures(t *testing.T) {
	t.Parallel()
	item := judgedEvaluation(t, false, "checks_passed")
	revision, scenario := planRevisionOf(item), scenarioOf(item)
	r := newCandidateReplay(t, item, withUITest(item))
	r.store.RegisterSensitiveValue("project-secret-91")
	report := ranUIReport(revision, scenario, true, "<b>x</b> project-secret-91", "seeded")
	// The same capture on both sides is one screen record, the base's.
	shared := report.Clone()
	results := items(member(shared, "results"))
	candidate := field(results[0], "candidate").(*jsjson.Object)
	steps := slices.Clone(items(member(candidate, "steps")))
	steps[2] = uiStep("test", "failed", "mismatch", "<b>x</b> project-secret-91", uiShot(uiBaseShot, "/orders"))
	shared.Set("results", []any{results[0].(*jsjson.Object).Clone().Set("candidate", candidate.Clone().Set("steps", steps))})
	for _, variant := range []struct {
		name    string
		report  *jsjson.Object
		screens int
	}{{"distinct captures", report, 2}, {"one capture on both sides", shared, 1}} {
		t.Run(variant.name, func(t *testing.T) {
			r := newCandidateReplay(t, item, withUITest(item))
			r.store.RegisterSensitiveValue("project-secret-91")
			if err := r.acceptEvaluation(t, item, evaluated(item, variant.report)); err != nil {
				t.Fatal(err)
			}
			run := r.storedRun(t, item)
			round, _ := field(items(member(run, "attempts"))[len(items(member(run, "attempts")))-1], "round").(float64)
			runID := text(run, "id")
			reportID := UITestReportID(runID, round)
			wantSummary := jsjson.Obj("reportId", reportID, "round", round, "planRevision", revision, "status", "ran", "skipReason", nil,
				"scenarios", []any{jsjson.Obj("scenarioId", scenario, "base", "passed", "candidate", "failed", "screenshots", float64(variant.screens))},
				"refused", 1.0)
			if got := asJSON(member(run, "uiTestReport")); got != asJSON(wantSummary) {
				t.Errorf("summary %s\nwant %s", got, asJSON(wantSummary))
			}
			reports := r.storedKind(t, "uiTestReports")
			if len(reports) != 1 || text(reports[0], "id") != reportID || text(reports[0], "runId") != runID ||
				field(reports[0], "round") != round || field(reports[0], "planRevision") != revision {
				t.Fatalf("reports %s", asJSON(reports))
			}
			stored := reports[0]
			if err := cstore.Validate("uiTestReports", jsjson.MustStringify(stored)); err != nil {
				t.Fatalf("the report is no uiTestReports record: %v", err)
			}
			byID := map[string]*jsjson.Object{}
			for _, screen := range r.storedKind(t, "screens") {
				if text(screen, "uiReportId") != "" {
					byID[text(screen, "id")] = screen
				}
			}
			if len(byID) != variant.screens {
				t.Fatalf("%d UI captures, want %d", len(byID), variant.screens)
			}
			for _, screen := range byID {
				if text(screen, "runId") != runID || field(screen, "round") != round || text(screen, "uiReportId") != reportID {
					t.Errorf("capture %s", asJSON(screen))
				}
			}
			for _, side := range []string{"base", "candidate"} {
				steps := items(field(items(member(stored, "results"))[0], side, "steps"))
				last := steps[len(steps)-1]
				if side == "candidate" {
					last = steps[2]
					if got := text(last, "observed"); got != "<b>x</b> [redacted]" {
						t.Errorf("observed %q", got)
					}
				}
				id := text(last, "screen", "screenId")
				screen, ok := byID[id]
				if !ok || text(last, "screen", "status") != "captured" {
					t.Fatalf("%s step %s names no capture", side, asJSON(last))
				}
				// The record a capture is kept in is that of the side that first showed it.
				digest := uiBaseShot
				if side == "candidate" && variant.screens == 2 {
					digest = uiCandidateShot
				}
				if text(screen, "digest") != digest || text(screen, "side") != map[bool]string{true: "base", false: side}[digest == uiBaseShot] {
					t.Errorf("%s step's capture %s", side, asJSON(screen))
				}
			}
		})
	}
}

// No text of a UI test report keeps a test account's username or password: a seed command that echoes the
// password into its log, a page that shows the username, a path that holds it, a refused file named after it
// and a test's step text leave only the account's placeholders in the report, the run (its profile, which
// declares the values, aside), the captures' records and the audit.
func TestUIReportTextsLoseTheAccountValues(t *testing.T) {
	t.Parallel()
	item := judgedEvaluation(t, false, "checks_passed")
	revision, scenario := planRevisionOf(item), scenarioOf(item)
	r := newCandidateReplay(t, item, withUITest(item))
	report := ranUIReport(revision, scenario, true, "Signed in as "+uiUsername, "created "+uiUsername+" with "+uiPassword)
	sides := member(report, "sides").(*jsjson.Object)
	report.Set("sides", sides.Clone().Set("base", uiSide("seeded "+uiPassword).Set("browser", "Chrome "+uiUsername)))
	report.Set("refused", []any{jsjson.Obj("file", ".milo-evaluation/ui/"+uiUsername+".json", "scenarioId", nil, "reason", "unsafe_path")})
	written := uiTestOf(scenario, "signed in as "+uiUsername)
	report.Set("tests", []any{written})
	if err := r.acceptEvaluation(t, item, evaluated(item, report)); err != nil {
		t.Fatal(err)
	}
	run := r.storedRun(t, item)
	run.Delete("profile")
	// The fixed tests run as the evaluator wrote them; the report shows them masked.
	run.Delete("evaluationUiTests")
	texts := []string{asJSON(run)}
	for _, kind := range []store.Kind{"uiTestReports", "screens"} {
		for _, record := range r.storedKind(t, kind) {
			texts = append(texts, asJSON(record))
		}
	}
	entries, err := r.store.History(t.Context(), text(run, "projectId"), 0, store.PageSize)
	if err != nil {
		t.Fatal(err)
	}
	texts = append(texts, fmt.Sprint(entries))
	for _, value := range []string{uiUsername, uiPassword} {
		for _, kept := range texts {
			if strings.Contains(kept, value) {
				t.Errorf("%q is kept in %s", value, kept)
			}
		}
	}
	stored := r.storedKind(t, "uiTestReports")[0]
	for _, want := range []string{"[account:member.password]", "[account:member.username]"} {
		if !strings.Contains(asJSON(stored), want) {
			t.Errorf("the report shows no %s: %s", want, asJSON(stored))
		}
	}
}

// The first evaluation of a plan revision fixes the UI tests it wrote, also when its judge stalled and the report
// says they were not run; a later evaluation of the revision keeps the fixed ones; a first evaluation whose
// writer fixed no probe fixes no UI test either, as the next evaluation writes both anew; a report of another
// plan revision fixes nothing and leaves the run no report.
func TestTheFirstEvaluationOfAPlanRevisionFixesItsUITests(t *testing.T) {
	t.Parallel()
	passed, stalled := judgedEvaluation(t, false, "checks_passed"), judgedEvaluation(t, true, "repairing")
	fixed := []any{uiTestOf(scenarioOf(passed), "fixed")}
	for _, c := range []struct {
		name   string
		item   *jsjson.Object
		report func(revision float64, scenario string) *jsjson.Object
		before []any
		want   func(scenario string) any
		status string
		// noProbes is a result whose writer declared no probe.
		noProbes bool
	}{
		{"a first evaluation", passed, func(revision float64, scenario string) *jsjson.Object {
			return ranUIReport(revision, scenario, false, "", "seeded")
		}, nil, func(scenario string) any { return []any{uiTestOf(scenario, "orders")} }, "ran", false},
		{"a first evaluation whose judge stalled", stalled, func(revision float64, scenario string) *jsjson.Object {
			return skippedUIReport(revision, "not_run", []any{uiTestOf(scenario, "written")})
		}, nil, func(scenario string) any { return []any{uiTestOf(scenario, "written")} }, "skipped", false},
		{"a first evaluation that fixed no probe", passed, func(revision float64, scenario string) *jsjson.Object {
			return ranUIReport(revision, scenario, false, "", "seeded")
		}, nil, func(string) any { return jsjson.Undefined{} }, "ran", true},
		{"a later evaluation", passed, func(revision float64, scenario string) *jsjson.Object {
			return ranUIReport(revision, scenario, false, "", "seeded")
		}, fixed, func(string) any { return fixed }, "ran", false},
		{"a report of another plan revision", passed, func(revision float64, scenario string) *jsjson.Object {
			return ranUIReport(revision+1, scenario, false, "", "seeded")
		}, nil, func(string) any { return jsjson.Undefined{} }, "", false},
	} {
		t.Run(c.name, func(t *testing.T) {
			t.Parallel()
			edit := withUITest(c.item)
			r := newCandidateReplay(t, c.item, func(kind string, record *jsjson.Object) {
				edit(kind, record)
				if kind == "runs" && text(record, "id") == text(c.item, "args", "id") && c.before != nil {
					record.Set("evaluationUiTests", c.before)
				}
			})
			scenario := scenarioOf(c.item)
			result := evaluated(c.item, c.report(planRevisionOf(c.item), scenario))
			if c.noProbes {
				assessment := member(result, "businessAssessment").(*jsjson.Object)
				result.Set("businessAssessment", assessment.Clone().Set("probes", []any{}).Set("receipts", []any{}))
			}
			if err := r.acceptEvaluation(t, c.item, result); err != nil {
				t.Fatal(err)
			}
			if c.noProbes {
				if fixed := member(r.storedRun(t, c.item), "evaluationProbes"); !nullish(fixed) && len(items(fixed)) > 0 {
					t.Fatalf("the evaluation fixed probes: %s", asJSON(fixed))
				}
			}
			run := r.storedRun(t, c.item)
			if got, want := presentJSON(member(run, "evaluationUiTests")), presentJSON(c.want(scenario)); got != want {
				t.Errorf("fixed %s, want %s", got, want)
			}
			if got := textOf(field(run, "uiTestReport", "status")); got != c.status {
				t.Errorf("the run shows a %q report, want %q", got, c.status)
			}
			if c.status == "" && len(r.storedKind(t, "uiTestReports")) != 0 {
				t.Error("a report of another plan revision was kept")
			}
		})
	}
}

// withEarlierUITests is a recorded run's edit that gives it an earlier evaluation's UI test report, with report,
// and the plan revision's fixed UI tests, with fixed.
func withEarlierUITests(item *jsjson.Object, report, fixed bool) func(kind string, record *jsjson.Object) {
	id := text(item, "args", "id")
	return func(kind string, record *jsjson.Object) {
		if kind != "runs" || text(record, "id") != id {
			return
		}
		if report {
			record.Set("uiTestReport", jsjson.Obj("reportId", "earlier-report", "round", 1.0, "planRevision", 1.0, "status", "ran",
				"skipReason", nil, "scenarios", []any{jsjson.Obj("scenarioId", "earlier", "base", "passed", "candidate", "failed",
					"screenshots", 1.0)}, "refused", 0.0))
		}
		if fixed {
			record.Set("evaluationUiTests", []any{uiTestOf("earlier", "earlier")})
		}
	}
}

// Every recorded evaluation and build made on a run that shows an earlier evaluation's UI test report — an
// evaluation without a report of its own, any new build, one that goes on to its evaluation or one that failed
// its checks — leaves the run without the earlier report, and every plan adoption made on a run with fixed UI
// tests leaves it without them, so the new revision's first evaluation fixes its own; everything else they write
// is what the TypeScript service wrote. A build keeps the fixed UI tests its evaluation runs.
func TestNoEarlierUITestReportOutlivesTheWorkAfterIt(t *testing.T) {
	t.Parallel()
	evaluations := recordedCalls(t, "acceptEvaluation", func(*jsjson.Object) bool { return true })
	builds := recordedCalls(t, "accept", func(item *jsjson.Object) bool {
		return text(item, "args", "candidate", "kind") == "change" && recordedRun(item, "before") != nil
	})
	plans := recordedCalls(t, "acceptPlan", func(item *jsjson.Object) bool {
		before, after := recordedRun(item, "before"), recordedRun(item, "after")
		return before != nil && after != nil && nullish(member(before, "benchmark")) &&
			len(items(member(after, "plans"))) > len(items(member(before, "plans")))
	})
	for _, group := range []struct {
		name          string
		calls         []*jsjson.Object
		report, fixed bool
	}{{"evaluation", evaluations, true, false}, {"build", builds, true, false}, {"plan", plans, false, true}} {
		for i, item := range group.calls {
			t.Run(fmt.Sprintf("%s#%d %s", group.name, i, text(item, "test")), func(t *testing.T) {
				t.Parallel()
				r := newCandidateReplay(t, item, withEarlierUITests(item, group.report, group.fixed))
				if err := r.call(t, item); err != nil {
					t.Fatal(err)
				}
				compareCandidateRecords(t, r, item)
			})
		}
	}
	t.Run("a build keeps the fixed UI tests", func(t *testing.T) {
		t.Parallel()
		item := builds[0]
		r := newCandidateReplay(t, item, withEarlierUITests(item, true, true))
		if err := r.call(t, item); err != nil {
			t.Fatal(err)
		}
		run := r.storedRun(t, item)
		if _, kept := run.Get("uiTestReport"); kept {
			t.Errorf("the earlier report stayed: %s", asJSON(member(run, "uiTestReport")))
		}
		if got := asJSON(member(run, "evaluationUiTests")); got != asJSON([]any{uiTestOf("earlier", "earlier")}) {
			t.Errorf("the build changed the fixed UI tests: %s", got)
		}
	})
}

// A write of an evaluation's acceptance that fails leaves no UI test report and no capture of it: the run and
// every record are as they were and nothing is audited.
func TestAFailedAcceptanceKeepsNoUIReport(t *testing.T) {
	t.Parallel()
	item := judgedEvaluation(t, false, "checks_passed")
	r := newCandidateReplay(t, item, withUITest(item))
	before := r.records(t)
	intercepted := &interceptedStore{StateStore: r.store, before: func(_ context.Context, kind store.Kind) error {
		if kind == "runs" {
			return errConnectionLost
		}
		return nil
	}}
	r.ctx, r.results = replayServer(t, item, intercepted)
	report := ranUIReport(planRevisionOf(item), scenarioOf(item), true, "missing", "seeded")
	if err := r.acceptEvaluation(t, item, evaluated(item, report)); !errors.Is(err, errConnectionLost) {
		t.Fatalf("got %v, want the lost write", err)
	}
	assertRecords(t, r, before)
	if reports := r.storedKind(t, "uiTestReports"); len(reports) != 0 {
		t.Fatalf("kept %s", asJSON(reports))
	}
}

// Three evaluations whose rounds failed alike and differ only in their UI test reports — none, a candidate that
// failed its UI test, tests not run — end the run with the repeated failure, as the same evaluations without
// any report would.
func TestRoundsThatDifferOnlyInUIResultsRepeatTheSameFailure(t *testing.T) {
	t.Parallel()
	item := judgedEvaluation(t, false, "repairing")
	revision, scenario := planRevisionOf(item), scenarioOf(item)
	edit := withUITest(item)
	for _, reports := range [][]*jsjson.Object{
		{nil, ranUIReport(revision, scenario, true, "missing", "seeded"), skippedUIReport(revision, "scenario_failed", nil)},
		{nil, nil, nil},
	} {
		r := newCandidateReplay(t, item, func(kind string, record *jsjson.Object) {
			edit(kind, record)
			if kind == "runs" && text(record, "id") == text(item, "args", "id") {
				record.Set("budget", field(record, "budget").(*jsjson.Object).Clone().
					Set("limits", jsjson.Obj("activeMs", 86_400_000.0, "rounds", 10.0)))
			}
		})
		built := items(member(recordedRun(item, "before"), "attempts"))
		next := built[len(built)-1].(*jsjson.Object)
		for i, report := range reports {
			if i > 0 {
				// The next build: one more round, built as the last, to be evaluated.
				run := r.storedRun(t, item)
				rounds, _ := run.Number("rounds")
				attempts := slices.Clone(items(member(run, "attempts")))
				attempts = append(attempts, next.Clone().Set("round", rounds+1))
				run.Set("attempts", attempts).Set("rounds", rounds+1).Set("status", "running").Set("stage", "evaluating").
					Set("phase", "evaluating").Set("reason", nil)
				revision, _ := run.Number("revision")
				if err := r.store.Atomic(t.Context(), func(ctx context.Context) error {
					_, err := r.store.Put(ctx, "runs", jsjson.MustStringify(run), int64(revision))
					return err
				}); err != nil {
					t.Fatal(err)
				}
			}
			if err := r.acceptEvaluation(t, item, evaluated(item, report)); err != nil {
				t.Fatalf("evaluation %d: %v", i+1, err)
			}
		}
		run := r.storedRun(t, item)
		if text(run, "reason") != runsdomain.RepeatedFailureReason || text(run, "status") != "failed" {
			t.Errorf("reports %s: the run ended %s (%s), want the repeated failure", asJSON(reports), text(run, "status"), text(run, "reason"))
		}
	}
}
