package control

import (
	"testing"

	"github.com/haandol/milo/server/internal/api/platform/ports"
)

// A step that follows a round already running reads the commit's source once per process: the round's later
// steps take that read instead of reading the whole repository again.
func TestStepsFollowingARunningRoundReadTheSourceOncePerProcess(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a conductor step > answers the state machine", "dispatchPass", 0)
	c.runner.hold()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	conductor := c.conductor(c.queued)
	answer, err := c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": 0}, csHeldSliceMS)
	if err != nil || answer.Next != ports.Continue {
		t.Fatalf("the first step answered %+v, %v", answer, err)
	}
	started := c.src.snapshotReads()
	if started == 0 {
		t.Fatal("the round started without reading its source")
	}
	for loop := 1; loop <= 2; loop++ {
		answer, err = c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": loop}, csHeldSliceMS)
		if err != nil || answer.Next != ports.Continue {
			t.Fatalf("following step %d answered %+v, %v", loop, answer, err)
		}
	}
	if reads := c.src.snapshotReads(); reads != started {
		t.Fatalf("following steps read the source %d more times", reads-started)
	}
	c.runner.release()
	answer, err = c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": 3}, csFinishSliceMS)
	if err != nil || answer.Next != ports.End {
		t.Fatalf("the last step answered %+v, %v", answer, err)
	}
	if builds := c.cs.buildsSoFar(); len(builds) != 1 {
		t.Fatalf("builds started %v", builds)
	}
}

// A step in another process reads the source itself; when the provider does not answer that read, the round
// still running is left to the next step rather than ending the run, and the next step accepts its result.
func TestAFollowingStepWhoseSourceReadIsUnansweredLeavesTheRoundToTheNextStep(t *testing.T) {
	t.Parallel()
	c := csQueuedChange(t, "control-steps.test.ts > a conductor step > answers the state machine", "dispatchPass", 0)
	c.runner.hold()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	conductor := c.conductor(c.queued)
	answer, err := c.step(map[string]any{"runId": c.queued, "conductor": conductor, "loop": 0}, csHeldSliceMS)
	if err != nil || answer.Next != ports.Continue {
		t.Fatalf("the first step answered %+v, %v", answer, err)
	}
	other := c.compose()
	c.src.setUnavailable(true)
	answer, err = c.stepOn(other, map[string]any{"runId": c.queued, "conductor": conductor, "loop": 1}, csHeldSliceMS)
	if err != nil || answer.Next != ports.Continue {
		t.Fatalf("the step whose read went unanswered answered %+v, %v", answer, err)
	}
	if run := c.record("runs", c.queued); textAt(run, "status") != "running" {
		t.Fatalf("after an unanswered source read the run is %s", asJSON(run))
	}
	c.src.setUnavailable(false)
	c.runner.release()
	answer, err = c.stepOn(other, map[string]any{"runId": c.queued, "conductor": conductor, "loop": 2}, csFinishSliceMS)
	if err != nil || answer.Next != ports.End {
		t.Fatalf("the next step answered %+v, %v", answer, err)
	}
	if run := c.record("runs", c.queued); textAt(run, "status") == "failed" || textAt(run, "status") == "running" {
		t.Fatalf("the run did not end with its round's result: %s", asJSON(run))
	}
	if builds := c.cs.buildsSoFar(); len(builds) != 1 {
		t.Fatalf("builds started %v", builds)
	}
}
