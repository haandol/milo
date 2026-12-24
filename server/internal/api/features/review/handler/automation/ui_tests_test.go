package automation

import (
	"context"
	"fmt"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// uiTestReportOf is the summary of a UI test report whose candidate failed its UI test.
func uiTestReportOf() *jsjson.Object {
	return jsjson.Obj("reportId", "report", "round", 1.0, "planRevision", 1.0, "status", "ran", "skipReason", nil,
		"scenarios", []any{jsjson.Obj("scenarioId", "lookup", "base", "passed", "candidate", "failed", "screenshots", 1.0)}, "refused", 0.0)
}

// rewriteRuns rewrites, in place, every change run the world's store holds with change.
func (w *replayWorld) rewriteRuns(change func(run *jsjson.Object) *jsjson.Object) {
	w.t.Helper()
	pool := w.db.Pool(1)
	defer pool.Close()
	for _, body := range w.records()["runs"] {
		value, _ := jsjson.Parse(body)
		run := value.(*jsjson.Object)
		if kind, _ := run.String("kind"); kind != string(cstore.RunKindChange) {
			continue
		}
		id, _ := run.String("id")
		revision, _ := run.Number("revision")
		rewritten := string(jsjson.MustStringify(change(run.Clone())))
		for _, statement := range []string{
			"UPDATE documents SET body=$3 WHERE kind='runs' AND id=$1 AND revision=$2",
			"UPDATE revisions SET body=$3 WHERE kind='runs' AND id=$1 AND revision=$2",
		} {
			if _, err := pool.Exec(context.Background(), statement, id, int64(revision), rewritten); err != nil {
				w.t.Fatal(err)
			}
		}
	}
}

// Every recorded call that judged a pull request's tier, made again with every change run showing a UI test
// report whose candidate failed its UI test: the provider is called as the TypeScript service called it, and
// every record, the pull requests' tiers, their facts and eligibility included, is the one the TypeScript service
// wrote, but for the report the runs keep.
func TestAFailedUITestReportChangesNoTierOrEligibility(t *testing.T) {
	judged := 0
	for i, value := range rpList(rpFixture(), "cases") {
		item := value.(*jsjson.Object)
		if rpAt(item, "failure") != nil || !rpJudges(item) {
			continue
		}
		valid := true
		for kind, texts := range rpState(rpAt(item, "before")) {
			for _, body := range texts {
				valid = valid && cstore.Validate(kind, []byte(body)) == nil
			}
		}
		if !valid {
			continue
		}
		judged++
		t.Run(fmt.Sprintf("%s#%d", rpText(item, "test"), i), func(t *testing.T) {
			t.Parallel()
			w := newReplayWorld(t, item)
			w.rewriteRuns(func(run *jsjson.Object) *jsjson.Object { return run.Set("uiTestReport", uiTestReportOf()) })
			if _, err := w.call(item); err != nil {
				t.Fatal(err)
			}
			for _, missed := range w.missed {
				t.Errorf("a port call the TypeScript service did not make: %s", missed)
			}
			for _, entries := range [][]*replayEntry{w.source, w.runner} {
				for _, entry := range entries {
					if !entry.used {
						t.Errorf("a port call the Go service did not make: %s", rpText(entry.entry, "operation"))
					}
				}
			}
			w.rewriteRuns(func(run *jsjson.Object) *jsjson.Object {
				if report, ok := run.Get("uiTestReport"); !ok || rpJSON(report) != rpJSON(uiTestReportOf()) {
					t.Errorf("run %s lost its report", rpText(run, "id"))
				}
				run.Delete("uiTestReport")
				return run
			})
			rpCompareAfter(t, w, item)
		})
	}
	if judged == 0 {
		t.Fatal("no recorded judgment")
	}
}
