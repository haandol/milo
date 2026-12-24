package deliveryhandler

import (
	"context"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// firstPublication is a recorded publishRun call that made a run's first publication: the provider took it at
// once, nothing was written onto the pull request by a person, and no record changed while it answered.
func firstPublication(t *testing.T) *jsjson.Object {
	t.Helper()
	for _, value := range list(services, "cases") {
		item := value.(*jsjson.Object)
		if text(item, "call") != "publishRun" || at(item, "failure") != nil || injected(item) {
			continue
		}
		publishes := 0
		for _, entry := range list(item, "source") {
			if text(entry, "operation") == "publish" && text(entry, "authorized") == "ok" && at(entry, "failure") == nil {
				publishes++
			}
		}
		before := recordedSet(state(at(item, "before")))
		if publishes == 1 && len(before["operations"]) == 0 && len(before["pulls"]) == 0 {
			return item
		}
	}
	t.Fatal("no recorded first publication")
	return nil
}

// gatedSource holds the provider's publication until it is released, and counts the publications sent.
type gatedSource struct {
	*recordedSource
	entered   chan struct{}
	release   chan struct{}
	sent      atomic.Int32
	enterOnce sync.Once
	// hidden makes the branch show no pull request while the publication is held, as a provider shows before
	// the write lands.
	hidden atomic.Bool
}

func (s *gatedSource) Publish(ctx context.Context, connection cstore.SourceConnection, credential sourceport.Credential,
	input sourceport.PublishInput, authorize sourceport.Authorize) (*cstore.RemotePull, error) {
	s.sent.Add(1)
	s.enterOnce.Do(func() { close(s.entered) })
	<-s.release
	return s.recordedSource.Publish(ctx, connection, credential, input, authorize)
}

func (s *gatedSource) FindPull(ctx context.Context, target sourceport.Target, credential sourceport.Credential, branch string) (*cstore.RemotePull, error) {
	if s.hidden.Load() {
		return nil, nil
	}
	return s.recordedSource.FindPull(ctx, target, credential, branch)
}

func gated(t *testing.T, r *replay) *gatedSource {
	t.Helper()
	source := &gatedSource{recordedSource: r.source, entered: make(chan struct{}), release: make(chan struct{})}
	r.ctx = newContext(t, r, source)
	r.delivery = r.newDelivery(r.ctx)
	return source
}

func waitFor(t *testing.T, condition func() bool) {
	t.Helper()
	deadline := time.Now().Add(10 * time.Second)
	for !condition() {
		if time.Now().After(deadline) {
			t.Fatal("timed out")
		}
		time.Sleep(time.Millisecond)
	}
}

// tests/delivery-contract.test.ts ("concurrent calls for one run share a single publication"): two calls of
// one run's publication at the same time send it once and both answer the pull request it made, which is
// recorded as the TypeScript service recorded it; a read-back asked for meanwhile joins it instead of reading.
func TestConcurrentPublicationsOfARunShareOne(t *testing.T) {
	item := firstPublication(t)
	r := newReplay(t, item)
	source := gated(t, r)
	args := at(item, "args").(*jsjson.Object)
	actor := r.actor(t, text(args, "actor"))
	runID := text(args, "runId")
	type answer struct {
		pull *Pull
		err  error
	}
	answers := make(chan answer, 3)
	go func() {
		pull, err := r.delivery.PublishRun(context.Background(), actor, text(args, "projectId"), runID)
		answers <- answer{pull, err}
	}()
	<-source.entered
	if !r.delivery.Publishing(runID) {
		t.Fatal("the run is not shown as publishing while its publication is sent")
	}
	go func() {
		pull, err := r.delivery.PublishRun(context.Background(), actor, text(args, "projectId"), runID)
		answers <- answer{pull, err}
	}()
	go func() {
		pull, err := r.delivery.SettleRun(context.Background(), actor, text(args, "projectId"), runID)
		answers <- answer{pull, err}
	}()
	// Both later calls wait for the one publication; give them time to join before it is released.
	time.Sleep(50 * time.Millisecond)
	close(source.release)
	var ids []string
	for range 3 {
		got := <-answers
		if got.err != nil {
			t.Fatal(got.err)
		}
		ids = append(ids, got.pull.Value.ID)
	}
	if ids[0] != ids[1] || ids[1] != ids[2] {
		t.Fatalf("the calls answered different pull requests: %v", ids)
	}
	if sent := source.sent.Load(); sent != 1 {
		t.Fatalf("sent %d publications, want 1", sent)
	}
	if r.delivery.Publishing(runID) {
		t.Fatal("the run is still shown as publishing")
	}
	compareAfter(t, r, item)
}

// tests/authority-races.test.ts, tests/delivery-contract.test.ts ("a write whose response was lost is never
// sent again"): two services — two invocations — publishing the same run at the same time send it once. The one
// that finds the other's admitted write only reads it back, and while the provider shows nothing of it yet,
// answers outcome_unknown and sends nothing; the publication that was sent is recorded once.
func TestTwoInvocationsSendOnePublication(t *testing.T) {
	item := firstPublication(t)
	r := newReplay(t, item)
	source := gated(t, r)
	other := NewDelivery(r.ctx, projectshandler.NewApprovals(r.ctx, requestshandler.DecisionScope{Ctx: r.ctx}), r.waits)
	args := at(item, "args").(*jsjson.Object)
	actor := r.actor(t, text(args, "actor"))
	first := make(chan error, 1)
	go func() {
		_, err := r.delivery.PublishRun(context.Background(), actor, text(args, "projectId"), text(args, "runId"))
		first <- err
	}()
	<-source.entered
	source.hidden.Store(true)
	_, err := other.PublishRun(t.Context(), actor, text(args, "projectId"), text(args, "runId"))
	if failureOf(err) != "outcome_unknown" {
		t.Fatalf("the second invocation answered %v, want outcome_unknown", err)
	}
	source.hidden.Store(false)
	close(source.release)
	if err := <-first; err != nil {
		t.Fatal(err)
	}
	if sent := source.sent.Load(); sent != 1 {
		t.Fatalf("sent %d publications, want 1", sent)
	}
	waitFor(t, func() bool { return !r.delivery.Publishing(text(args, "runId")) })
}
