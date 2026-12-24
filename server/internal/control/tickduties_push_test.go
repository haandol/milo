package control

import (
	"context"
	"fmt"
	"slices"
	"sync/atomic"
	"testing"

	controlhandler "github.com/haandol/milo/server/internal/api/features/control/handler"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > is held to two
// approvals by the next scheduled pass, within a minute, at a polling interval of %i ms
func TestTickDutiesPushIsHeldToTwoApprovalsWithinAMinute(t *testing.T) {
	t.Parallel()
	for _, interval := range []int{30_000, 120_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("is held to two approvals by the next scheduled pass, within a minute, at a polling interval of %d ms", interval), tdOptions{})
			// The first scheduled pass ticks the project, which reads the pull request.
			passes := tw.scheduled()
			passes.run(1)
			tdRequired(t, tw.rule(), 1)
			// Right after it, a person pushes a new head.
			pushedAt := tw.clock.Now()
			carol := "user:carol"
			tw.source.pushHuman(tw.remote, &carol, nil)
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			if held := holds.at(t, tw.remote); held-pushedAt > tdMinute {
				t.Fatalf("held %d ms after the push", held-pushedAt)
			}
			// The head is held until it is judged again; nothing of it merged meanwhile.
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
		})
	}
}

// tdPushClassify wraps the loop's automation to observe its tier processing.
type tdPushClassify struct {
	controlhandler.Automation
	classify func(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error)
}

func (a tdPushClassify) Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error) {
	return a.classify(ctx, actor, projectID, id)
}

// tdPushConsider wraps the loop's landing to observe its steps.
type tdPushConsider struct {
	controlhandler.Landing
	consider func(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *controlhandler.Pull) error
}

func (l tdPushConsider) Consider(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *controlhandler.Pull) error {
	return l.consider(ctx, admin, project, pull)
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > is read for a
// new head once a scheduled pass, while the rest of its reconciliation keeps the polling interval of %i ms
//
// The spies on classify and landing.consider see the control loop's calls (the TypeScript spies saw every call of
// the services, which only the loop makes here).
func TestTickDutiesPushIsReadOnceAPassBetweenItsProjectTicks(t *testing.T) {
	t.Parallel()
	for _, interval := range []int{120_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("is read for a new head once a scheduled pass, while the rest of its reconciliation keeps the polling interval of %d ms", interval), tdOptions{})
			passes := tw.scheduled()
			passes.run(1)
			var classified, considered atomic.Int32
			tw.rewireLoop(func(loop *controlhandler.LoopServices) {
				automation, landing := loop.Automation, loop.Landing
				loop.Automation = tdPushClassify{automation, func(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error) {
					classified.Add(1)
					return automation.Classify(ctx, actor, projectID, id)
				}}
				loop.Landing = tdPushConsider{landing, func(ctx context.Context, admin *cstore.User, project *cstore.Project, pull *controlhandler.Pull) error {
					considered.Add(1)
					return landing.Consider(ctx, admin, project, pull)
				}}
			})
			mark := tw.source.mark()
			passes.run(1)
			// Nothing moved: one read of the pull request, and no tier processing or landing before its project's tick.
			if reads := tw.source.count(mark, "pull", nil); reads != 1 {
				t.Fatalf("%d reads of the pull request, want 1", reads)
			}
			if classified.Load() != 0 || considered.Load() != 0 {
				t.Fatalf("%d tier processings and %d landing steps, want none", classified.Load(), considered.Load())
			}
			tdRequired(t, tw.rule(), 1)
		})
	}
}

// tdPushed is the project ticked once by the first scheduled pass, and a person's push right after it.
func tdPushed(t *testing.T, name string) (*tdWorld, *tdPassesOf, int64) {
	t.Helper()
	tw := tdNew(t, name, tdOptions{})
	passes := tw.scheduled()
	passes.run(1)
	tdRequired(t, tw.rule(), 1)
	pushedAt := tw.clock.Now()
	carol := "user:carol"
	tw.source.pushHuman(tw.remote, &carol, nil)
	return tw, passes, pushedAt
}

const tdPushEarlier = "a person’s push to a CodeCommit pull request in apply mode > whose new head an earlier read recorded, or whose hold was not written > "

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > whose new head an
// earlier read recorded, or whose hold was not written > is held to two approvals by the next scheduled pass when,
// after the push, %s
func TestTickDutiesPushIsHeldAfterAnEarlierRead(t *testing.T) {
	t.Parallel()
	reads := map[string]func(tw *tdWorld){
		"a member refreshes it on the console": func(tw *tdWorld) {
			if _, err := tw.services.Delivery.Refresh(context.Background(), tw.actor, tw.project, tw.pullID); err != nil {
				t.Fatal(err)
			}
		},
		"an administrator asks Milo to merge it": func(tw *tdWorld) {
			pull, err := tw.services.Automation.Merge(context.Background(), tw.actor, tw.project, tw.pullID)
			if err != nil {
				t.Fatal(err)
			}
			if state := textAt(pull.Object, "mergeState"); state != "blocked" {
				t.Fatalf("merge state %q, want blocked", state)
			}
		},
	}
	for name, read := range reads {
		t.Run(name, func(t *testing.T) {
			tw, passes, pushedAt := tdPushed(t, tdPushEarlier+"is held to two approvals by the next scheduled pass when, after the push, "+name)
			read(tw)
			if recorded, provider := textAt(tw.pullRecord(), "remote", "headSha"), tw.source.pull(tw.remote).HeadSHA; recorded != provider {
				t.Fatalf("recorded head %s, provider head %s", recorded, provider)
			}
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			if held := holds.at(t, tw.remote); held-pushedAt > tdMinute {
				t.Fatalf("held %d ms after the push", held-pushedAt)
			}
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > whose new head an
// earlier read recorded, or whose hold was not written > is held by the next scheduled pass when the push lands
// between its project tick's tier processing and its merge
func TestTickDutiesPushIsHeldWhenItLandsBetweenTierProcessingAndMerge(t *testing.T) {
	t.Parallel()
	tw := tdNew(t, tdPushEarlier+"is held by the next scheduled pass when the push lands between its project tick's tier processing and its merge", tdOptions{})
	passes := tw.scheduled()
	var pushedAt atomic.Int64
	pushedAt.Store(-1)
	original := tw.services.LoopServices
	tw.rewireLoop(func(loop *controlhandler.LoopServices) {
		automation := loop.Automation
		loop.Automation = tdPushClassify{automation, func(ctx context.Context, actor *cstore.User, projectID, id string) (*controlhandler.Pull, error) {
			answer, err := automation.Classify(ctx, actor, projectID, id)
			if pushedAt.Load() < 0 {
				carol := "user:carol"
				tw.source.pushHuman(tw.remote, &carol, nil)
				pushedAt.Store(tw.clock.Now())
			}
			return answer, err
		}}
	})
	passes.run(1)
	tw.rewireLoop(func(loop *controlhandler.LoopServices) { *loop = original })
	if pushedAt.Load() < 0 {
		t.Fatal("no tier processing ran")
	}
	// The tick's merge read recorded the person's head, which no tier processing saw.
	if recorded, provider := textAt(tw.pullRecord(), "remote", "headSha"), tw.source.pull(tw.remote).HeadSHA; recorded != provider {
		t.Fatalf("recorded head %s, provider head %s", recorded, provider)
	}
	tdRequired(t, tw.rule(), 1)
	holds := tw.watchHolds()
	passes.run(1)
	tdRequired(t, tw.rule(), 2)
	if held := holds.at(t, tw.remote); held-pushedAt.Load() > tdMinute {
		t.Fatalf("held %d ms after the push", held-pushedAt.Load())
	}
	if tw.source.merges() != 0 {
		t.Fatal("a merge")
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > whose new head an
// earlier read recorded, or whose hold was not written > writes at the next scheduled pass a hold the provider
// refused once, and nothing merges meanwhile
func TestTickDutiesPushWritesARefusedHoldAtTheNextPass(t *testing.T) {
	t.Parallel()
	tw, passes, pushedAt := tdPushed(t, tdPushEarlier+"writes at the next scheduled pass a hold the provider refused once, and nothing merges meanwhile")
	holds := tw.watchHolds()
	write := tw.source.around["requestReview"]
	var refusals atomic.Int32
	refusals.Store(1)
	tw.source.wrap("requestReview", func(args []any, next func() (any, error)) (any, error) {
		if refusals.Add(-1) >= 0 {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		return write(args, next)
	})
	passes.run(1)
	// The refused write sent nothing and changed nothing.
	if refusals.Load() > 0 {
		t.Fatal("no write was refused")
	}
	tdRequired(t, tw.rule(), 1)
	if head := tw.source.pull(tw.remote).HeadSHA; textAt(tw.pullRecord(), "reviewRequest", "headSha") == head {
		t.Fatal("the refused hold is recorded as written")
	}
	passes.run(1)
	tdRequired(t, tw.rule(), 2)
	if held := holds.at(t, tw.remote); held-pushedAt > 2*tdMinute {
		t.Fatalf("held %d ms after the push", held-pushedAt)
	}
	if tw.source.merges() != 0 {
		t.Fatal("a merge")
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > whose new head an
// earlier read recorded, or whose hold was not written > reads a hold whose answer was lost back at the next
// scheduled pass, sending it once
func TestTickDutiesPushReadsALostHoldBack(t *testing.T) {
	t.Parallel()
	tw, passes, _ := tdPushed(t, tdPushEarlier+"reads a hold whose answer was lost back at the next scheduled pass, sending it once")
	tw.watchHolds()
	write := tw.source.around["requestReview"]
	var sent atomic.Int32
	var lose atomic.Bool
	lose.Store(true)
	tw.source.wrap("requestReview", func(args []any, next func() (any, error)) (any, error) {
		sent.Add(1)
		answer, err := write(args, next)
		if lose.CompareAndSwap(true, false) {
			// The provider set the rule, but its answer and the read right after it were lost.
			var once atomic.Bool
			tw.source.wrap("reviewState", func(_ []any, next func() (any, error)) (any, error) {
				if once.CompareAndSwap(false, true) {
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
				return next()
			})
			return nil, domain.NewError(domain.OutcomeUnknown)
		}
		return answer, err
	})
	passes.run(1)
	tdRequired(t, tw.rule(), 2)
	head := tw.source.pull(tw.remote).HeadSHA
	if textAt(tw.pullRecord(), "reviewRequest", "headSha") == head {
		t.Fatal("the lost hold is recorded as written")
	}
	holds := func() []string {
		var states []string
		for _, operation := range tw.list("operations") {
			if textAt(operation, "projectId") == tw.project && textAt(operation, "tierWrite", "kind") == "review_request" &&
				textAt(operation, "tierWrite", "headSha") == head {
				states = append(states, textAt(operation, "state"))
			}
		}
		return states
	}
	if got := holds(); !slices.Equal(got, []string{"unknown"}) {
		t.Fatalf("hold receipts %v, want [unknown]", got)
	}
	passes.run(1)
	if got := holds(); !slices.Equal(got, []string{"confirmed"}) {
		t.Fatalf("hold receipts %v, want [confirmed]", got)
	}
	tdMatch(t, "review request", member(tw.pullRecord(), "reviewRequest"), `{"headSha":"`+head+`"}`)
	if sent.Load() != 1 {
		t.Fatalf("%d rule writes, want 1", sent.Load())
	}
	if tw.source.merges() != 0 {
		t.Fatal("a merge")
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > whose new head an
// earlier read recorded, or whose hold was not written > holds the first head of a pull request Milo delivers by the
// next scheduled pass
//
// The second pull request is delivered by the case's analysis and change runs between its passes, which the
// fixture runner here does not produce: the case starts from the TypeScript state its second pass began with, the
// second pull request delivered at the instant its first pass ended.
func TestTickDutiesPushHoldsTheFirstHeadOfAPullRequestMiloDelivers(t *testing.T) {
	t.Parallel()
	name := tdPushEarlier + "holds the first head of a pull request Milo delivers by the next scheduled pass"
	tw := tdNew(t, name, tdOptions{N: 1})
	deliveredAt := tw.rec.call(t, "dispatchPass", 0).NowAfter
	var delivered string
	for _, pull := range tw.list("pulls") {
		if id := textAt(pull, "id"); id != tw.pullID {
			delivered = textAt(pull, "remote", "remoteId")
		}
	}
	if delivered == "" {
		t.Fatal("no second pull request delivered")
	}
	if tw.source.rule(delivered) != nil {
		t.Fatal("the delivered pull request has a rule already")
	}
	holds := tw.watchHolds()
	passes := tw.scheduled()
	passes.run(1)
	tdRequired(t, tw.source.rule(delivered), 2)
	if held := holds.at(t, delivered); held-deliveredAt > tdMinute {
		t.Fatalf("held %d ms after its delivery", held-deliveredAt)
	}
	if tw.source.merges() != 0 {
		t.Fatal("a merge")
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > is held to two
// approvals by the next scheduled pass when the member whose run delivered it was made a viewer, at a polling
// interval of %i ms
func TestTickDutiesPushIsHeldWhenItsDeliveringMemberIsAViewer(t *testing.T) {
	t.Parallel()
	for _, interval := range []int{30_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("a person’s push to a CodeCommit pull request in apply mode > is held to two approvals by the next scheduled pass when the member whose run delivered it was made a viewer, at a polling interval of %d ms", interval), tdOptions{})
			if actor := tw.run(textAt(tw.pullRecord(), "runId")).ActorID; actor != "dana" {
				t.Fatalf("delivered by %s, want dana", actor)
			}
			passes := tw.scheduled()
			passes.run(1)
			tw.member(tw.actor, "dana", cstore.Viewer)
			pushedAt := tw.clock.Now()
			carol := "user:carol"
			head := tw.source.pushHuman(tw.remote, &carol, nil)
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			if held := holds.at(t, tw.remote); held-pushedAt > tdMinute {
				t.Fatalf("held %d ms after the push", held-pushedAt)
			}
			// Its tier processing goes on under an administrator's authority: the new head is checked and reviewed.
			tasks := tw.pullTasks(head)
			if len(tasks) == 0 {
				t.Fatal("no task of the new head")
			}
			for _, task := range tasks {
				if textAt(task, "actorId") == "dana" {
					t.Fatal("a task of the new head under dana")
				}
			}
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
		})
	}
}

// tests/dispatch-tick-duties.test.ts > a person’s push to a CodeCommit pull request in apply mode > holds the new head
// of a stopped pull request to two approvals by the next scheduled pass when the member whose run delivered it was
// made a viewer, at a polling interval of %i ms
func TestTickDutiesPushHoldsTheNewHeadOfAStoppedPullRequest(t *testing.T) {
	t.Parallel()
	for _, interval := range []int{30_000, 600_000} {
		t.Run(fmt.Sprint(interval), func(t *testing.T) {
			tw := tdNew(t, fmt.Sprintf("holds the new head of a stopped pull request to two approvals by the next scheduled pass when the member whose run delivered it was made a viewer, at a polling interval of %d ms", interval), tdOptions{})
			// The request was cancelled before the first pass: its pull request's review stops.
			for _, request := range tw.list("requests") {
				if textAt(request, "state") != "cancelled" {
					t.Fatalf("request state %q, want cancelled", textAt(request, "state"))
				}
			}
			passes := tw.scheduled()
			passes.run(1)
			tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped"}`)
			tdRequired(t, tw.rule(), 1)
			tw.member(tw.actor, "dana", cstore.Viewer)
			pushedAt := tw.clock.Now()
			carol := "user:carol"
			head := tw.source.pushHuman(tw.remote, &carol, nil)
			holds := tw.watchHolds()
			passes.run(1)
			tdWantRule(t, tw.rule(), &tdRule{Required: 2, Members: tdPool})
			if held := holds.at(t, tw.remote); held-pushedAt > tdMinute {
				t.Fatalf("held %d ms after the push", held-pushedAt)
			}
			tdMatch(t, "judgment", member(tw.pullRecord(), "tierJudgment"), `{"status":"stopped","headSha":"`+head+`"}`)
			// The stopped pull request starts no review or re-check of the new head, and nothing merges.
			if tasks := tw.pullTasks(head); len(tasks) != 0 {
				t.Fatalf("%d tasks of the new head, want none", len(tasks))
			}
			passes.run(2)
			tdRequired(t, tw.rule(), 2)
			if tw.source.merges() != 0 {
				t.Fatal("a merge")
			}
		})
	}
}
