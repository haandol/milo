package control

import (
	"context"
	"encoding/json"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/api/services"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// The ported cases of tests/delivery-step-recovery.test.ts: a conductor step that publishes a finished change
// stops inside the provider call, and the deployment then only runs dispatcher passes on the same durable state,
// in a fresh process.

// dsStop says how far the stopped publication's write got.
type dsStop string

const (
	// dsUnsent: nothing was sent.
	dsUnsent dsStop = "unsent"
	// dsSent: sending started but the provider never made the PR.
	dsSent dsStop = "sent"
	// dsCreated: the provider made the PR and the answer was lost.
	dsCreated dsStop = "created"
)

// dsFresh is a fresh process on the stopped one's store: its own store connection, services, source (the one
// provider both processes write to), lease store and conductors, on the same clock.
type dsFresh struct {
	services   *services.Services
	source     *csSource
	leases     *fakeLeases
	conductors *fakeConductors
}

// dsStopped is the stopped step's world, the fresh process, the run and what the stopped publication's late
// authorization answered.
type dsStopped struct {
	*csCase
	fresh *dsFresh
	run   string

	mu sync.Mutex
	// late is what the stopped process's authorization answered when it woke up after recovery.
	late  error
	woken bool

	resume func()
	step   chan error
}

// dsStoppedStep is stoppedStep of the TypeScript file: the case's records at its first pass, a change run whose
// conductor step publishes on the stopped process's source, which stops inside the provider call as stop says,
// and a fresh process on the same store.
func dsStoppedStep(t *testing.T, name string, stop dsStop) *dsStopped {
	t.Helper()
	c := csSeeded(t, name, "dispatchPass", 0, worldOptions{})
	if c.queued == "" {
		t.Fatalf("%s: the seeded state has no queued change run", name)
	}
	fresh := dsNewFresh(t, c)
	d := &dsStopped{csCase: c, fresh: fresh, run: c.queued, step: make(chan error, 1)}
	gate := make(chan struct{})
	var once sync.Once
	d.resume = func() { once.Do(func() { close(gate) }) }
	reached := make(chan struct{})
	c.src.mu.Lock()
	c.src.publish = func(ctx context.Context, connection cstore.SourceConnection, input sourceport.PublishInput,
		authorize sourceport.Authorize) (*cstore.RemotePull, error) {
		switch stop {
		case dsCreated:
			if _, err := fresh.source.Publish(ctx, connection, sourceport.Credential{}, input, authorize); err != nil {
				return nil, err
			}
		case dsSent:
			if err := authorize(ctx); err != nil {
				return nil, err
			}
		}
		close(reached)
		<-gate
		if stop == dsUnsent {
			err := authorize(ctx)
			d.mu.Lock()
			d.late, d.woken = err, true
			d.mu.Unlock()
		}
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	c.src.mu.Unlock()
	if _, err := c.pass(PassOptions{BudgetMS: MS(0), HandoffBy: MS(0)}); err != nil {
		t.Fatal(err)
	}
	conductor := c.conductor(d.run)
	event, _ := json.Marshal(map[string]any{"runId": d.run, "conductor": conductor})
	go func() {
		_, err := ConductorStep(context.Background(), c.services, event, c.conductors, 60_000, 0)
		d.step <- err
	}()
	// The stopped step is let go before the services close.
	t.Cleanup(d.wake)
	select {
	case <-reached:
	case err := <-d.step:
		t.Fatalf("the step ended (%v) before it reached the provider", err)
	}
	return d
}

// dsNewFresh is a fresh process on the case's store.
func dsNewFresh(t *testing.T, c *csCase) *dsFresh {
	t.Helper()
	s := c.database.Store()
	for _, value := range c.first.Sensitive {
		s.RegisterSensitiveValue(value)
	}
	source := newCSSource(t)
	runner := newFakeRunner()
	context0, err := services.NewContext(platform.Dependencies{Store: s, Source: source, Events: newFakeTracker(t, c.clock),
		Runner: runner, Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"},
		Concurrency: 2, Now: c.clock.Now})
	if err != nil {
		t.Fatal(err)
	}
	composed, err := services.New(context0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		runner.release()
		_ = composed.Close(context.Background())
		forget(composed)
	})
	return &dsFresh{services: composed, source: source, leases: newFakeLeases(c.clock, 0), conductors: newFakeConductors()}
}

// wake lets the stopped step continue, as a frozen invocation that thaws after recovery would, and waits for it.
func (d *dsStopped) wake() {
	d.resume()
	if d.step != nil {
		<-d.step
		d.step = nil
	}
}

// pass is a dispatcher pass of the fresh process: the recovered passes share one state machine service, which
// never started the stopped step's conductor.
func (d *dsStopped) pass() {
	d.t.Helper()
	app := Application{Store: d.fresh.leases, Services: d.fresh.services}
	if _, err := DispatchPass(context.Background(), app, d.fresh.conductors, PassOptions{BudgetMS: MS(0), HandoffBy: MS(0),
		Now: d.clock.Now, TelemetryWait: Wait(0)}); err != nil {
		d.t.Fatal(err)
	}
}

// receipt is the run's publication write receipt as the store keeps it.
func (d *dsStopped) receipt() *jsjson.Object {
	d.t.Helper()
	var found []*jsjson.Object
	for _, operation := range d.list("operations") {
		if textAt(operation, "targetId") == d.run {
			found = append(found, operation)
		}
	}
	if len(found) != 1 {
		d.t.Fatalf("%d receipts of the run", len(found))
	}
	return found[0]
}

func (d *dsStopped) projectPulls() []*jsjson.Object {
	var out []*jsjson.Object
	for _, pull := range d.list("pulls") {
		if textAt(pull, "projectId") == d.projectID {
			out = append(out, pull)
		}
	}
	return out
}

// dsMatches fails the test unless the record has each member at its value.
func dsMatches(t *testing.T, what string, record *jsjson.Object, members map[string]any) {
	t.Helper()
	for key, want := range members {
		if got := member(record, key); asJSON(got) != asJSON(want) {
			t.Fatalf("%s %s is %s, want %s: %s", what, key, asJSON(got), asJSON(want), asJSON(record))
		}
	}
}

// tests/delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher
// passes only > shows a transmitted publication without a visible result as awaiting confirmation, sending nothing
func TestAStoppedTransmittedPublicationAwaitsConfirmationAndSendsNothing(t *testing.T) {
	t.Parallel()
	d := dsStoppedStep(t, "delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher passes only > shows a transmitted publication", dsSent)
	receipt := d.receipt()
	dsMatches(t, "receipt", receipt, map[string]any{"kind": "publish", "state": "sent", "transmissionStarted": true})
	d.clock.Add(ports.StoppedAdmissionMS + 1_000)
	d.pass()
	d.pass()
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"status": "awaiting_external", "stage": "publication_waiting",
		"reason": "outcome_unknown", "resultId": nil})
	// Nothing is resent and no other write of the logical change gets through while it is unclear.
	if published := d.fresh.source.published(); published != 0 {
		t.Fatalf("%d publications", published)
	}
	dsMatches(t, "receipt", d.record("operations", textAt(receipt, "id")), map[string]any{"state": "sent", "transmissionStarted": true})
	if _, err := d.fresh.services.Delivery.PublishRun(context.Background(), d.actor, d.projectID, d.run); errorCode(err) != domain.OutcomeUnknown {
		t.Fatalf("publishing again answered %v, want outcome_unknown", err)
	}
	if published := d.fresh.source.published(); published != 0 {
		t.Fatalf("%d publications", published)
	}
	if pulls := d.projectPulls(); len(pulls) != 0 {
		t.Fatalf("pulls %v", pulls)
	}
}

// tests/delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher
// passes only > releases an admitted publication that sent nothing once its step has surely ended, so it is
// published once
func TestAStoppedUnsentPublicationIsReleasedOnceItsStepSurelyEndedAndPublishedOnce(t *testing.T) {
	t.Parallel()
	d := dsStoppedStep(t, "delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher passes only > releases an admitted publication", dsUnsent)
	receipt := d.receipt()
	id := textAt(receipt, "id")
	dsMatches(t, "receipt", receipt, map[string]any{"kind": "publish", "state": "sent", "transmissionStarted": false})
	// While the admitting invocation may still run, a pass leaves its admission alone.
	d.clock.Add(60_000)
	d.pass()
	dsMatches(t, "receipt", d.record("operations", id), map[string]any{"state": "sent", "transmissionStarted": false})
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"stage": "checks_passed"})
	// Past the longest invocation that could have admitted it, nothing can still send it: it is released.
	d.clock.Add(ports.StoppedAdmissionMS)
	d.pass()
	d.pass()
	dsMatches(t, "receipt", d.record("operations", id), map[string]any{"state": "failed", "transmissionStarted": false})
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"status": "awaiting_external", "stage": "publication_waiting",
		"resultId": nil})
	if published := d.fresh.source.published(); published != 0 {
		t.Fatalf("%d publications", published)
	}
	// Delivering again admits one fresh, authority-checked write.
	pull, err := d.fresh.services.Delivery.PublishRun(context.Background(), d.actor, d.projectID, d.run)
	if err != nil {
		t.Fatal(err)
	}
	if published, pulls := d.fresh.source.published(), d.fresh.source.pullCount(); published != 1 || pulls != 1 {
		t.Fatalf("%d publications, %d pull requests", published, pulls)
	}
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"status": "completed", "resultId": pull.Value.ID})
	dsMatches(t, "receipt", d.record("operations", id), map[string]any{"state": "confirmed"})
	// The stopped step wakes up: its admission no longer authorizes anything, and nothing it records sticks.
	d.wake()
	d.mu.Lock()
	late, woken := d.late, d.woken
	d.mu.Unlock()
	if !woken || errorCode(late) != domain.Conflict {
		t.Fatalf("the late authorization answered %v (woken %v), want conflict", late, woken)
	}
	if published := d.src.published(); published != 0 {
		t.Fatalf("the stopped process published %d times", published)
	}
	if published := d.fresh.source.published(); published != 1 {
		t.Fatalf("%d publications", published)
	}
	dsMatches(t, "receipt", d.record("operations", id), map[string]any{"state": "confirmed"})
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"status": "completed", "resultId": pull.Value.ID})
}

// tests/delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher
// passes only > reads back a PR the provider made before the step stopped and keeps the one active PR
func TestAStoppedPublicationsPRTheProviderMadeIsReadBackAndKeptAlone(t *testing.T) {
	t.Parallel()
	d := dsStoppedStep(t, "delivery-step-recovery.test.ts > a publication stopped inside a conductor step, recovered by dispatcher passes only > reads back a PR", dsCreated)
	if published := d.fresh.source.published(); published != 1 {
		t.Fatalf("%d publications", published)
	}
	d.clock.Add(ports.StoppedAdmissionMS + 1_000)
	d.pass()
	d.pass()
	pulls := d.projectPulls()
	if len(pulls) != 1 {
		t.Fatalf("%d pulls", len(pulls))
	}
	if published, remote := d.fresh.source.published(), d.fresh.source.pullCount(); published != 1 || remote != 1 {
		t.Fatalf("%d publications, %d pull requests", published, remote)
	}
	dsMatches(t, "run", d.record("runs", d.run), map[string]any{"status": "completed", "stage": "published",
		"resultId": textAt(pulls[0], "id")})
	dsMatches(t, "receipt", d.receipt(), map[string]any{"state": "confirmed"})
}
