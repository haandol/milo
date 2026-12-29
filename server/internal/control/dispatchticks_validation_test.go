package control

import (
	"context"
	"encoding/json"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// dtReviews answer the reviews a validation asks the runner for as the TypeScript FixtureRunner's stepwise reviews:
// a review starts as a new execution (or follows the one a step attaches to), keeps running behind the gate until
// it opens, ends with its step (detached) or its cancellation, and answers as the TypeScript runner answered the
// case's reviews, in order.
type dtReviews struct {
	c       *dtCase
	gate    chan struct{}
	once    sync.Once
	mu      sync.Mutex
	answers []*rt.RuntimeReviewResult
}

func (c *dtCase) answerReviews() *dtReviews {
	reviews := &dtReviews{c: c, gate: make(chan struct{})}
	for _, made := range c.portCalls("runner", "assess") {
		if len(made.Answer) == 0 || string(made.Answer) == "null" {
			continue
		}
		answer := &rt.RuntimeReviewResult{}
		if err := json.Unmarshal(made.Answer, answer); err != nil {
			c.t.Fatal(err)
		}
		reviews.answers = append(reviews.answers, answer)
	}
	runner := c.w.runner
	runner.mu.Lock()
	defer runner.mu.Unlock()
	runner.assess = func(ctx context.Context, input *jsjson.Object, lifecycle *runtimeplatform.Lifecycle) (*rt.RuntimeReviewResult, error) {
		var detach <-chan struct{}
		if lifecycle != nil && lifecycle.Detach != nil {
			detach = lifecycle.Detach.Done()
		}
		id := ""
		if lifecycle != nil && lifecycle.Attach != "" {
			runner.mu.Lock()
			_, known := runner.executions[lifecycle.Attach]
			if known {
				runner.attached = append(runner.attached, lifecycle.Attach)
			}
			runner.mu.Unlock()
			if !known {
				return nil, &runtimeplatform.InfrastructureFailure{Code: domain.NotReady}
			}
			id = lifecycle.Attach
		} else {
			if ctx.Err() != nil {
				return nil, domain.NewError(domain.Cancelled)
			}
			if lifecycle != nil && lifecycle.Waiting != nil {
				if err := lifecycle.Waiting(ctx); err != nil {
					return nil, err
				}
			}
			if lifecycle != nil && lifecycle.Detach != nil && lifecycle.Detach.Err() != nil {
				return nil, runtimeplatform.ErrWorkDetached
			}
			var err error
			if id, err = platform.RandomUUID(); err != nil {
				return nil, err
			}
			if lifecycle != nil && lifecycle.Started != nil {
				if _, err := lifecycle.Started(ctx, id); err != nil {
					return nil, err
				}
			}
			runner.mu.Lock()
			runner.executions[id] = input
			runner.started = append(runner.started, id)
			runner.mu.Unlock()
			c.runner.mu.Lock()
			c.runner.builds = append(c.runner.builds, id)
			c.runner.mu.Unlock()
		}
		select {
		case <-reviews.gate:
		case <-detach:
			return nil, runtimeplatform.ErrWorkDetached
		case <-ctx.Done():
			runner.mu.Lock()
			delete(runner.executions, id)
			runner.mu.Unlock()
			return nil, domain.NewError(domain.Cancelled)
		}
		reviews.mu.Lock()
		defer reviews.mu.Unlock()
		if len(reviews.answers) == 0 {
			return nil, domain.NewError(domain.ToolUnavailable)
		}
		answer := reviews.answers[0]
		reviews.answers = reviews.answers[1:]
		return answer, nil
	}
	c.t.Cleanup(reviews.release)
	return reviews
}

func (r *dtReviews) release() { r.once.Do(func() { close(r.gate) }) }

// tests/dispatch-ticks.test.ts > work a tick starts beside itself > detaches at the handoff a validation the last
// tick of a scheduled pass admits, so each pass hands over in time and the next continues it
func TestDispatchTicksDetachesAValidationAtTheHandoffAndTheNextPassContinuesIt(t *testing.T) {
	t.Parallel()
	f := dtTicketWorkCase(t, dtBeside+"detaches at the handoff a validation the last tick of a scheduled pass admits, so each pass hands over in time and the next continues it", 200, 1)
	// The pull requests 10, 11 and 12 are marked examples — 10 for training, 11 and 12 for validation — and a policy
	// is drafted from the first, as the TypeScript case did through the review automation before its passes.
	f.replay(f.rec.call(t, "runs.advance", 0), f.rec.call(t, "dispatchPass", 1))
	example := func(remoteID string) *jsjson.Object {
		return f.one("examples", "pull request "+remoteID+"'s example", func(record *jsjson.Object) bool {
			return textAt(record, "remote", "remoteId") == remoteID
		})
	}
	validation := []string{textAt(example("11"), "id"), textAt(example("12"), "id")}
	policy := f.one("policies", "the drafted policy", nil)
	revision, _ := policy.Number("revision")
	// The first case's review goes on for three minutes; the validation's announcement is lost.
	reviews := f.answerReviews()
	var mu sync.Mutex
	releaseAt := int64(-1)
	queues := &dtHappening{at: f.start + dtMinute + 10_000, act: func() {
		if _, err := NewJobs(f.w.services).Enqueue(context.Background(), f.admin(), f.project, cstore.PolicyValidate,
			textAt(policy, "id"), &revision, validation); err != nil {
			t.Errorf("the validation could not be queued: %v", err)
		}
		mu.Lock()
		releaseAt = f.start + 4*dtMinute + 10_000
		mu.Unlock()
	}}
	meanwhile := func(until int64) {
		mu.Lock()
		due := releaseAt >= 0 && until >= releaseAt
		if due {
			releaseAt = -1
		}
		mu.Unlock()
		if due {
			reviews.release()
		}
	}
	started := len(f.runner.started())
	passes := f.passes(1, 5, dtScheduleOptions{happenings: []*dtHappening{queues}, meanwhile: meanwhile})
	dtHandedOver(t, passes)
	if len(passes.ran) != 5 {
		t.Errorf("%d passes ran, want 5", len(passes.ran))
	}
	if gap := dtMax(dtGaps(f.readInstants())); gap > f.pollInterval() {
		t.Errorf("reads %d ms apart", gap)
	}
	job := f.one("controlJobs", "the validation", nil)
	dtField(t, "the validation", job, "state", "completed", "error", nil)
	// Each later pass followed the review the first one started, and each case was reviewed once.
	builds := f.runner.started()
	if len(builds) != started+2 {
		t.Fatalf("%d reviews started, want 2", len(builds)-started)
	}
	f.w.runner.mu.Lock()
	attached := slices.Clone(f.w.runner.attached)
	f.w.runner.mu.Unlock()
	if len(attached) == 0 {
		t.Error("no later pass followed the review")
	}
	for _, id := range attached {
		if id != builds[started] {
			t.Errorf("a pass followed %s, not the first review %s", id, builds[started])
		}
	}
	var expected []string
	rows, _ := member(f.w.record("policies", textAt(policy, "id")), "validation").([]any)
	for _, row := range rows {
		expected = append(expected, textAt(row, "expected"))
	}
	if !slices.Equal(expected, []string{"medium", "high"}) {
		t.Errorf("the validation expected %v, want medium and high", expected)
	}
}
