package deliveryhandler

import (
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// uiScenario is one scenario of a UI test report's summary.
func uiScenario(id, base, candidate string, screenshots float64) cstore.RunUITestReportScenario {
	return cstore.RunUITestReportScenario{ScenarioID: id, Base: cstore.RunUITestReportScenarioBase(base),
		Candidate: cstore.RunUITestReportScenarioBase(candidate), Screenshots: screenshots}
}

// uiLine is the one line of body that holds the text, failing the test without one.
func uiLine(t *testing.T, body string) string {
	t.Helper()
	var found []string
	for _, line := range strings.Split(body, "\n") {
		if strings.HasPrefix(line, "UI 테스트") {
			found = append(found, line)
		}
	}
	if len(found) != 1 {
		t.Fatalf("UI test lines %q in\n%s", found, body)
	}
	return found[0]
}

// The description of a run whose latest evaluation reports UI tests says, after the screen evidence and before
// what is unconfirmed, the round it judged and, when the tests ran, how many scenarios they tested, how many
// passed, failed and did not run after the change and before it, and how many screenshots were kept; when they
// did not run, why; either way where in Milo to see them. Nothing else of the description changes, after a
// later commit too, where the line names the evidence head.
func TestPublicationBodySummarizesTheUITestReport(t *testing.T) {
	t.Parallel()
	ran := &cstore.RunUITestReport{ReportID: "report", Round: 3, PlanRevision: 2, Status: "ran", Refused: 1,
		Scenarios: []cstore.RunUITestReportScenario{
			uiScenario("lookup", "passed", "failed", 2),
			uiScenario("export", "passed", "passed", 1),
			uiScenario("audit", "failed", "not_run", 0),
		}}
	skipped := func(reason string) *cstore.RunUITestReport {
		value := cstore.UITestReportSkipReason(reason)
		return &cstore.RunUITestReport{ReportID: "report", Round: 2, PlanRevision: 1, Status: "skipped", SkipReason: &value,
			Scenarios: []cstore.RunUITestReportScenario{}}
	}
	cases := []struct {
		name   string
		report *cstore.RunUITestReport
		want   []string
	}{
		{"ran", ran, []string{"라운드 3", "시나리오 3개", "변경 후 통과 1, 실패 1, 미실행 1", "변경 전 통과 2, 실패 1, 미실행 0",
			"스크린샷 3장", "판정에 쓰지 않는 리뷰 근거"}},
		{"no tests", skipped("no_tests"), []string{"라운드 2", "실행하지 않음(화면 단계 없음)"}},
		{"scenario failed", skipped("scenario_failed"), []string{"라운드 2", "실행하지 않음(시나리오 실패)"}},
		{"unproven", skipped("unproven"), []string{"라운드 2", "실행하지 않음(실행 근거 없는 시나리오)"}},
		{"not run", skipped("not_run"), []string{"라운드 2", "실행하지 않음(평가 미완료)"}},
		{"time exhausted", skipped("time_exhausted"), []string{"라운드 2", "실행하지 않음(시간 부족)"}},
	}
	for _, item := range list(recorded, "bodies") {
		run := as[cstore.RunsClass](t, at(item, "run"))
		request := PublicationRequest{ID: text(item, "request", "id"), Title: text(item, "request", "title"), Body: text(item, "request", "body")}
		for _, body := range list(item, "bodies") {
			var later *LaterCommit
			if object, ok := at(body, "later").(*jsjson.Object); ok {
				later = &LaterCommit{Kind: LaterCommitKind(text(object, "kind")), Label: text(object, "label"), TargetSHA: text(object, "targetSha")}
			}
			for _, c := range cases {
				reported := *run
				reported.UITestReport = c.report
				got := PublicationBody(request, &reported, later)
				line := uiLine(t, got)
				head := "UI 테스트: "
				if later != nil {
					head = "UI 테스트 (근거 head): "
				}
				if !strings.HasPrefix(line, head) || !strings.HasSuffix(line, "Milo 콘솔의 실행 "+run.ID+" 상세에서 확인") {
					t.Errorf("%s %s: %q", text(item, "name"), c.name, line)
				}
				// In this order.
				rest := line
				for _, part := range c.want {
					at := strings.Index(rest, part)
					if at < 0 {
						t.Errorf("%s %s: %q has no %q after the earlier parts", text(item, "name"), c.name, line, part)
						break
					}
					rest = rest[at+len(part):]
				}
				unconfirmed := strings.Index(got, "\n미확인:")
				if position := strings.Index(got, line); position < strings.Index(got, "업무 시나리오") || position > unconfirmed {
					t.Errorf("%s %s: the line is out of the evidence:\n%s", text(item, "name"), c.name, got)
				}
				if screen := strings.Index(got, "화면 증거:"); screen >= 0 && strings.Index(got, line) < screen {
					t.Errorf("%s %s: the line comes before the screen evidence:\n%s", text(item, "name"), c.name, got)
				}
				without := *run
				without.UITestReport = nil
				if strings.Replace(got, "\n\n"+line, "", 1) != PublicationBody(request, &without, later) {
					t.Errorf("%s %s: the line changed more of the description:\n%s", text(item, "name"), c.name, got)
				}
			}
		}
	}
}
