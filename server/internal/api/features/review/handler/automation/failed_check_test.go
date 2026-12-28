package automation

import (
	"context"
	"slices"
	"testing"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

const failedInstallation = "keeps a failed installation as failed checks"

// rpReviewsFailedHead reports whether the recorded call reviewed, or judged from a review, a head whose re-check
// failed, which Milo no longer does.
func rpReviewsFailedHead(item *jsjson.Object) bool {
	if rpText(item, "call") != "afterPullTask" {
		return false
	}
	task := rpAt(item, "args", "run", "pullTask")
	return slices.ContainsFunc(rpState(rpAt(item, "after"))["pulls"], func(body string) bool {
		pull, _ := jsjson.Parse(body)
		return rpText(pull, "id") == rpText(task, "pullId") && rpText(pull, "remote", "headSha") == rpText(task, "headSha") &&
			rpText(pull, "testedHeadSha") == rpText(task, "headSha") && rpAt(pull, "developmentPassed") == false
	})
}

// A head whose re-check failed is not reviewed: the pull request stays high and blocked with the reason, and
// nothing about it is written to the provider. The commit that passes the checks is reviewed.
func TestAHeadThatFailsItsChecksWaitsForOneThatPasses(t *testing.T) {
	t.Parallel()
	item := rpCaseOf(t, failedInstallation, "afterPullTask", func(item *jsjson.Object) bool {
		return rpText(item, "args", "run", "kind") == string(cstore.PullCheck) && rpReviewsFailedHead(item)
	})
	recorded := rpAt(item, "args", "run").(*jsjson.Object)
	projectID, pullID, head := rpText(recorded, "projectId"), rpText(recorded, "pullTask", "pullId"), rpText(recorded, "pullTask", "headSha")
	w := newReplayWorld(t, jsjson.Obj("before", rpAt(item, "before"), "now", rpAt(item, "now"), "source", []any{}, "runner", []any{},
		"capabilities", rpAt(item, "capabilities")))
	remote := rpAt(rpList(item, "source")[0], "answer").(*jsjson.Object)
	writes := []string{}
	w.extra = func(_ context.Context, operation string, input []any, _ sourceport.Authorize) (any, bool, error) {
		switch operation {
		case "pull":
			return remote, true, nil
		case "snapshot":
			return jsjson.Obj("sha", input[0], "complete", true, "files", []any{}), true, nil
		case "setTierLabel", "upsertTierComment", "requestReview", "merge":
			writes = append(writes, operation)
		}
		return nil, false, nil
	}
	reviews := func() (heads []string) {
		for _, run := range w.objects("runs", projectID) {
			if rpText(run, "kind") == string(cstore.RunKindPullReview) && rpText(run, "status") == "queued" {
				heads = append(heads, rpText(run, "pullTask", "headSha"))
			}
		}
		return heads
	}

	if err := w.automation.AfterPullTask(t.Context(), rpRun(t, recorded)); err != nil {
		t.Fatal(err)
	}
	pull := rpPull(t, w.object("pulls", pullID)).Value
	judgment, judged := pull.TierJudgment.Get()
	if !judged || judgment.Status != cstore.Stopped || judgment.Tier != cstore.PullTierLabelHigh || !slices.Contains(judgment.Reasons, checkFailed) {
		t.Errorf("the head that failed its checks is judged %+v, want high and stopped with the reason", judgment)
	}
	if queued := reviews(); len(queued) != 0 {
		t.Errorf("reviews queued for %v, want none", queued)
	}
	if len(writes) != 0 {
		t.Errorf("the provider received %v, want nothing", writes)
	}

	// A person pushes a commit whose re-check passes.
	next := "1111111111111111111111111111111111111111"
	remote = remote.Clone().Set("headSha", next)
	w.change(t.Context(), "pulls", pullID, func(pull *jsjson.Object) *jsjson.Object {
		return pull.Set("remote", rpAt(pull, "remote").(*jsjson.Object).Clone().Set("headSha", next))
	})
	checks := []any{}
	for _, check := range rpList(recorded, "checks") {
		checks = append(checks, check.(*jsjson.Object).Clone().Set("status", "passed").Set("exitCode", 0.0))
	}
	passed := recorded.Clone().Set("checks", checks).
		Set("pullTask", rpAt(recorded, "pullTask").(*jsjson.Object).Clone().Set("headSha", next))
	if err := w.automation.AfterPullTask(t.Context(), rpRun(t, passed)); err != nil {
		t.Fatal(err)
	}
	if queued := reviews(); !slices.Equal(queued, []string{next}) {
		t.Errorf("reviews queued for %v, want the head %s that passed (not %s)", queued, next, head)
	}
}
