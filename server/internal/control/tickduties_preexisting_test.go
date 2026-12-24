package control

import (
	"context"
	"strings"
	"testing"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/jsjson"
)

// tdDefectRunner is the fixture runner whose reviews also report one defect quoting DESIGN.md, which the change
// leaves as the base holds it, marked pre-existing or not.
type tdDefectRunner struct {
	*tdRunner
	preExisting bool
}

func (r *tdDefectRunner) Assess(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
	result, err := r.tdRunner.Assess(ctx, input, lifecycle)
	if err != nil || result == nil {
		return result, err
	}
	files, _ := member(input, "snapshot", "files").([]any)
	for _, file := range files {
		if textAt(file, "path") == "DESIGN.md" {
			path := "DESIGN.md"
			result.Review.Defects = append(result.Review.Defects, rt.PullReviewDefect{
				Summary: "The order lookup screen names no label for its search control.", Path: &path,
				Title: "Unlabelled order search control", PreExisting: r.preExisting,
				Evidence: []rt.Evidence{{Path: path, Digest: textAt(file, "digest"), Quote: "labelled keyboard controls"}},
			})
		}
	}
	return result, nil
}

// tdDiscovered are the discovered requests of the world.
func tdDiscovered(tw *tdWorld) []*jsjson.Object {
	var out []*jsjson.Object
	for _, request := range tw.list("requests") {
		if textAt(request, "origin") == "discovery" {
			out = append(out, request)
		}
	}
	return out
}

// A pre-existing defect the control service confirms at the base and the head leaves a low pull request low, is
// shown apart and becomes a discovered request of the delivering request; the same defect as the change's own
// keeps the pull request above low and discovers nothing.
func TestTickDutiesAConfirmedPreExistingDefectKeepsTheTierAndIsDiscovered(t *testing.T) {
	t.Parallel()
	for _, preExisting := range []bool{true, false} {
		// The seeded judgment is the recorded one; a member joining has the unchanged head judged again.
		const joins = "a member joins the project"
		tw := tdNew(t, tdAUnchanged+" > is held to two approvals by the next scheduled pass and keeps them until judged again when "+
			joins+", for a head "+tdAHeads[0], tdOptions{Runner: func(runner *tdRunner) runtimeplatform.Runner {
			return &tdDefectRunner{tdRunner: runner, preExisting: preExisting}
		}})
		passes := tw.scheduled()
		passes.run(1)
		reviewed := func() int {
			tw.runner.mu.Lock()
			defer tw.runner.mu.Unlock()
			return tw.runner.reviews
		}
		reviews := reviewed()
		tdAOtherInputs[joins](tw)
		passes.run(1)
		tdAUntilJudged(tw, passes, false)
		if reviewed() == reviews {
			t.Fatal("the head was not reviewed again")
		}
		judged := tw.pullRecord()
		judgment := member(judged, "tierJudgment")
		discovered := tdDiscovered(tw)
		if !preExisting {
			tdMatch(t, "the judgment", judgment, `{"status":"judged","tier":"medium","requiredApprovals":1}`)
			if len(discovered) != 0 {
				t.Fatalf("the change's own defect discovered %d requests", len(discovered))
			}
			continue
		}
		tdMatch(t, "the judgment", judgment, `{"status":"judged","tier":"low","requiredApprovals":0}`)
		if own, _ := member(judgment, "defects").([]any); len(own) != 0 {
			t.Fatalf("the judgment keeps %d defects of the change", len(own))
		}
		shown, _ := member(judgment, "preExistingDefects").([]any)
		if len(shown) != 1 || textAt(shown[0], "title") != "Unlabelled order search control" {
			t.Fatalf("pre-existing defects %s", jsjson.MustStringify(shown))
		}
		if len(discovered) != 1 || textAt(discovered[0], "title") != "Unlabelled order search control" ||
			!strings.Contains(textAt(discovered[0], "source", "objectId"), ":review-discovery:") {
			t.Fatalf("discovered %d requests", len(discovered))
		}
		run := tw.record("runs", textAt(judged, "runId"))
		if textAt(discovered[0], "parentId") != textAt(run, "requestId") {
			t.Fatal("the discovered request is not the delivering request's")
		}
	}
}
