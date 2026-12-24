package runshandler

import (
	"context"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// uiAccountsOf are the test accounts of the run's fixed profile, by their fixture values: what a UI test report
// shows by name only.
func uiAccountsOf(run *cstore.RunsClass) []domain.UIAccountValue {
	if run.Profile.Factory == nil || run.Profile.Factory.UITest == nil {
		return nil
	}
	accounts := make([]domain.UIAccountValue, 0, len(run.Profile.Factory.UITest.Accounts))
	for _, account := range run.Profile.Factory.UITest.Accounts {
		accounts = append(accounts, domain.UIAccountValue{Name: account.Key, Username: account.Value.Username, Password: account.Value.Password})
	}
	return accounts
}

// UITestReportID is the id of the UI test report of the run's evaluation that judged the round.
func UITestReportID(runID string, round float64) string {
	return js.PrefixUTF16(platform.Hash(jsjson.Obj("uiTestReport", runID, "round", round)), 36)
}

// uiScreenID is the id of a UI test capture of the run's evaluation that judged the round, by its PNG digest.
func uiScreenID(runID string, round float64, digest string) string {
	return js.PrefixUTF16(platform.Hash(jsjson.Obj("uiScreen", runID, "round", round, "digest", digest)), 36)
}

// recordUITestReport keeps the UI test report an evaluation of the run returned for the round it judged and the
// plan revision, and answers the summary the run carries (see Run.uiTestReport). The report is review evidence
// only: nothing of it reaches the evaluation's verdict, what follows it, the next build's input or a pull
// request's eligibility. Its captures become screen records of their own, each once by digest, on the side that
// first showed it; its steps name them by id. The texts the app, the seed command and the browser produced (a
// side's log and browser, a step's observed text and path, a test's step texts, a refused file's name) are
// untrusted: each account's username and password become the account's placeholder (domain.WithoutAccountValues)
// and the project's secrets are redacted before anything is stored. The writes are the caller's transaction's.
func (r *CandidateResults) recordUITestReport(ctx context.Context, run *entry[cstore.RunsClass], round, revision float64,
	report *jsjson.Object) (*jsjson.Object, error) {
	c := r.ctx
	redact, err := c.Store.Redactor(ctx, run.value.ProjectID)
	if err != nil {
		return nil, err
	}
	accounts := uiAccountsOf(run.value)
	masked := func(text string) string { return redact(domain.WithoutAccountValues(text, accounts)) }
	text := func(value any) any {
		if s, ok := value.(string); ok {
			return masked(s)
		}
		return nil
	}
	runID := run.value.ID
	reportID := UITestReportID(runID, round)
	pngs := map[string]string{}
	for _, screen := range items(member(report, "screens")) {
		if digest, png := textOf(field(screen, "digest")), textOf(field(screen, "png")); digest != "" && png != "" {
			pngs[digest] = png
		}
	}
	kept := map[string]string{} // digest → screen id
	keep := func(digest, side string, route any) (string, error) {
		if id, ok := kept[digest]; ok {
			return id, nil
		}
		id := uiScreenID(runID, round, digest)
		existing, err := getEntry[cstore.Screen](ctx, c, "screens", id)
		if err != nil {
			return "", err
		}
		expected := int64(0)
		if existing != nil {
			expected = int64(existing.value.Revision)
		}
		entity, err := c.Entity(run.value.ProjectID, id)
		if err != nil {
			return "", err
		}
		path, _ := route.(string)
		if path == "" {
			path = "/"
		}
		if _, err := c.Store.Put(ctx, "screens", jsjson.MustStringify(entity.Object().Set("runId", runID).Set("round", round).
			Set("route", path).Set("side", side).Set("digest", digest).Set("png", pngs[digest]).Set("uiReportId", reportID)), expected); err != nil {
			return "", err
		}
		kept[digest] = id
		return id, nil
	}
	step := func(value any, side string) (any, error) {
		var screen any
		if shown, ok := field(value, "screen").(*jsjson.Object); ok {
			status, path := textOf(member(shown, "status")), text(member(shown, "path"))
			var screenID any
			if digest := textOf(member(shown, "digest")); status == "captured" {
				if _, ok := pngs[digest]; ok {
					id, err := keep(digest, side, path)
					if err != nil {
						return nil, err
					}
					screenID = id
				} else {
					// A capture the evaluation did not carry is kept as one it left out.
					status = "omitted"
				}
			}
			screen = jsjson.Obj("status", status, "screenId", screenID, "path", path)
		}
		return jsjson.Obj("phase", field(value, "phase"), "status", field(value, "status"), "durationMs", field(value, "durationMs"),
			"failure", orNull(field(value, "failure")), "observed", text(field(value, "observed")), "screen", screen), nil
	}
	ran := func(value any, side string) (*jsjson.Object, error) {
		steps := []any{}
		for _, item := range items(field(value, "steps")) {
			recorded, err := step(item, side)
			if err != nil {
				return nil, err
			}
			steps = append(steps, recorded)
		}
		return jsjson.Obj("status", field(value, "status"), "reason", orNull(field(value, "reason")), "steps", steps), nil
	}
	results, scenarios := []any{}, []any{}
	for _, result := range items(member(report, "results")) {
		base, err := ran(field(result, "base"), "base")
		if err != nil {
			return nil, err
		}
		candidate, err := ran(field(result, "candidate"), "candidate")
		if err != nil {
			return nil, err
		}
		shown := map[any]bool{}
		for _, side := range []*jsjson.Object{base, candidate} {
			for _, item := range items(member(side, "steps")) {
				if id := field(item, "screen", "screenId"); !nullish(id) {
					shown[id] = true
				}
			}
		}
		results = append(results, jsjson.Obj("scenarioId", field(result, "scenarioId"), "base", base, "candidate", candidate))
		scenarios = append(scenarios, jsjson.Obj("scenarioId", field(result, "scenarioId"), "base", member(base, "status"),
			"candidate", member(candidate, "status"), "screenshots", float64(len(shown))))
	}
	var sides any
	if reported, ok := member(report, "sides").(*jsjson.Object); ok {
		side := func(value any) any {
			var preparation any
			if prepared, ok := field(value, "preparation").(*jsjson.Object); ok {
				preparation = jsjson.Obj("status", member(prepared, "status"), "durationMs", member(prepared, "durationMs"))
			}
			return jsjson.Obj("ran", field(value, "ran"), "reason", orNull(field(value, "reason")), "preparation", preparation,
				"log", text(field(value, "log")), "browser", text(field(value, "browser")))
		}
		sides = jsjson.Obj("base", side(member(reported, "base")), "candidate", side(member(reported, "candidate")))
	}
	// The tests are shown as the evaluator wrote them, but for any account value a step's text holds.
	tests := mapped(items(member(report, "tests")), func(test any) any {
		object, ok := test.(*jsjson.Object)
		if !ok {
			return test
		}
		return object.Clone().Set("steps", maskedTexts(member(object, "steps"), masked))
	})
	refused := mapped(items(member(report, "refused")), func(refusal any) any {
		return jsjson.Obj("file", text(field(refusal, "file")), "scenarioId", orNull(field(refusal, "scenarioId")), "reason", field(refusal, "reason"))
	})
	status, skipReason := member(report, "status"), orNull(member(report, "skipReason"))
	existing, err := getEntry[cstore.UITestReport](ctx, c, "uiTestReports", reportID)
	if err != nil {
		return nil, err
	}
	expected := int64(0)
	if existing != nil {
		expected = int64(existing.value.Revision)
	}
	entity, err := c.Entity(run.value.ProjectID, reportID)
	if err != nil {
		return nil, err
	}
	if _, err := c.Store.Put(ctx, "uiTestReports", jsjson.MustStringify(entity.Object().Set("runId", runID).Set("round", round).
		Set("planRevision", revision).Set("status", status).Set("skipReason", skipReason).Set("sides", sides).Set("tests", tests).
		Set("refused", refused).Set("results", results)), expected); err != nil {
		return nil, err
	}
	return jsjson.Obj("reportId", reportID, "round", round, "planRevision", revision, "status", status, "skipReason", skipReason,
		"scenarios", scenarios, "refused", float64(len(refused))), nil
}

// uiStepTexts are the members of a UI test step (and of its target, value and assertion) that hold free text;
// the rest name a kind, an account or a key the contract enumerates.
var uiStepTexts = map[string]bool{"route": true, "role": true, "name": true, "testId": true, "text": true, "label": true}

// maskedTexts is a JSON value of UI test steps with every free text member (see uiStepTexts) passed through mask.
func maskedTexts(value any, mask func(string) string) any {
	switch v := value.(type) {
	case []any:
		return mapped(v, func(item any) any { return maskedTexts(item, mask) })
	case *jsjson.Object:
		out := v.Clone()
		for _, key := range v.Keys() {
			if text, ok := member(v, key).(string); ok {
				if uiStepTexts[key] {
					out.Set(key, mask(text))
				}
				continue
			}
			out.Set(key, maskedTexts(member(v, key), mask))
		}
		return out
	}
	return value
}
