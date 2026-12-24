package projectshandler

import (
	"context"
	"errors"
	"math"
	"sync"
	"testing"

	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// writeOf is a publication with the key, a fingerprint and target of its own, no guard, a mutation that
// sends and answers {sha: written-key}, and reads that establish nothing; change adjusts it.
func writeOf(w *world, actor *cstore.User, key string, change func(*Write[any])) Write[any] {
	write := Write[any]{
		Actor: actor, ProjectID: w.project, Kind: cstore.Publish, Key: key, TargetID: "target-" + key,
		Fingerprint: "fingerprint-" + key,
		Guard:       func(context.Context) error { return nil },
		Mutate: func(ctx context.Context, authorize func(context.Context) error) (any, error) {
			if err := authorize(ctx); err != nil {
				return nil, err
			}
			return jsjson.Obj("sha", "written-"+key), nil
		},
		Reconcile: func(context.Context) (any, bool, error) { return nil, false, nil },
	}
	if change != nil {
		change(&write)
	}
	return write
}

func sendsThenFails(err error) func(context.Context, func(context.Context) error) (any, error) {
	return func(ctx context.Context, authorize func(context.Context) error) (any, error) {
		if failed := authorize(ctx); failed != nil {
			return nil, failed
		}
		return nil, err
	}
}

func reads(value any) func(context.Context) (any, bool, error) {
	return func(context.Context) (any, bool, error) { return value, true, nil }
}

// outcome is a write's outcome as the generator records it: its result, or its public failure's code and
// whether it is a commit limit refusal (`thrown` for any other failure).
func outcome(result any, err error) string {
	if err == nil {
		if _, undefined := result.(jsjson.Undefined); undefined {
			result = nil
		}
		return asJSON(jsjson.Obj("result", result))
	}
	code := string(codeOf(err))
	if code == "" {
		return `{"code":"thrown"}`
	}
	return asJSON(jsjson.Obj("code", code, "limit", sourceport.IsCommitLimitExceeded(err)))
}

// testdata/typescript-approvals.json `scenarios`, run in the generator's order on one store: each write's
// outcomes and the receipt it leaves are the TypeScript ones byte for byte.
func TestExternalWritesLeaveTheTypeScriptReceipts(t *testing.T) {
	w := newWorld(t, nil)
	actor := w.actor(t)
	perform := func(key string, change func(*Write[any])) func() (any, error) {
		return func() (any, error) { return Perform(t.Context(), w.actions, writeOf(w, actor, key, change)) }
	}
	guarded := 0
	scenarios := []struct {
		name  string
		steps []func() (any, error)
	}{
		{"confirmed", []func() (any, error){
			perform("confirmed:1", nil),
			perform("confirmed:1", func(w *Write[any]) { w.Reconcile = reads(jsjson.Obj("sha", "read-back")) }),
			perform("confirmed:1", func(w *Write[any]) { w.Fingerprint = "other" }),
		}},
		{"failed before transmission", []func() (any, error){
			perform("unsent:1", func(w *Write[any]) {
				w.Mutate = func(context.Context, func(context.Context) error) (any, error) {
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
			}),
			perform("unsent:1", nil),
		}},
		{"unknown", []func() (any, error){
			perform("unknown:1", func(w *Write[any]) { w.Mutate = sendsThenFails(errors.New("connection reset")) }),
			perform("unknown:1", nil),
			perform("unknown:1", func(w *Write[any]) { w.ReadOnly, w.Reconcile = true, reads(jsjson.Obj("sha", "read-back")) }),
		}},
		{"reconciled after an unclear send", []func() (any, error){
			perform("reconciled:1", func(w *Write[any]) {
				w.Mutate, w.Reconcile = sendsThenFails(errors.New("timeout")), reads(jsjson.Obj("sha", "read-back"))
			}),
		}},
		{"reconcile fails after an unclear send", []func() (any, error){
			perform("unread:1", func(w *Write[any]) {
				w.Mutate = sendsThenFails(errors.New("timeout"))
				w.Reconcile = func(context.Context) (any, bool, error) { return nil, false, errors.New("read failed") }
			}),
		}},
		{"commit limit", []func() (any, error){
			perform("limit:1", func(w *Write[any]) { w.Mutate = sendsThenFails(&sourceport.CommitLimitExceeded{}) }),
			perform("limit:1", nil),
		}},
		{"commit limit before transmission", []func() (any, error){
			perform("early-limit:1", func(w *Write[any]) {
				w.Mutate = func(context.Context, func(context.Context) error) (any, error) {
					return nil, &sourceport.CommitLimitExceeded{}
				}
			}),
		}},
		{"tier write", []func() (any, error){
			perform("tier:1", func(w *Write[any]) {
				w.Kind, w.TierWrite = cstore.OperationKindTierLabel, jsjson.Obj("kind", "tier_label", "tier", "low")
			}),
		}},
		{"intent", []func() (any, error){
			perform("intent:1", func(w *Write[any]) {
				w.Intent = jsjson.Obj("logicalKey", "logical", "branch", "milo/x", "head", nil,
					"base", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "changes", []any{})
			}),
		}},
		{"read-only without a receipt", []func() (any, error){
			perform("read-only:1", func(w *Write[any]) { w.ReadOnly = true }),
		}},
		{"guard refuses admission", []func() (any, error){
			perform("guarded:1", func(w *Write[any]) {
				w.Guard = func(context.Context) error { return domain.NewError(domain.Forbidden) }
			}),
		}},
		{"guard refuses transmission", []func() (any, error){
			perform("late-guard:1", func(w *Write[any]) {
				w.Guard = func(context.Context) error {
					guarded++
					if guarded > 1 {
						return domain.NewError(domain.Forbidden)
					}
					return nil
				}
			}),
		}},
		{"released before transmission", []func() (any, error){
			perform("released:1", func(write *Write[any]) {
				write.Mutate = func(ctx context.Context, authorize func(context.Context) error) (any, error) {
					if _, err := ReleaseUnsentOperations(ctx, w.ctx, AllAdmissions); err != nil {
						return nil, err
					}
					if err := authorize(ctx); err != nil {
						return nil, err
					}
					return jsjson.Obj("sha", "never"), nil
				}
			}),
		}},
		{"undefined result", []func() (any, error){
			perform("undefined:1", func(w *Write[any]) {
				w.Mutate = func(ctx context.Context, authorize func(context.Context) error) (any, error) {
					return jsjson.Undefined{}, authorize(ctx)
				}
			}),
		}},
	}
	for _, s := range scenarios {
		t.Run(s.name, func(t *testing.T) {
			want := at(w.fixture, "scenarios", s.name)
			for i, step := range s.steps {
				result, err := step()
				if got, want := outcome(result, err), asJSON(at(want, "outcomes").([]any)[i]); got != want {
					t.Fatalf("step %d: %s, want %s", i+1, got, want)
				}
			}
			kind := cstore.Publish
			if s.name == "tier write" {
				kind = cstore.OperationKindTierLabel
			}
			raw := w.raw(t, "operations", ReceiptID(w.project, kind, text(want, "key")))
			got := "null"
			if raw != nil {
				object, _ := record(raw)
				got = asJSON(object)
			}
			if wanted := asJSON(at(want, "receipt")); got != wanted {
				t.Fatalf("receipt\n got %s\nwant %s", got, wanted)
			}
		})
	}

	// testdata/typescript-approvals.json `sequenced`: the next key after a confirmed receipt.
	for base, want := range map[string]string{"confirmed": "confirmed:2", "unknown": "unknown:2", "fresh": "fresh:1"} {
		if key, err := w.actions.Sequenced(t.Context(), w.project, cstore.Publish, base); err != nil || key != want {
			t.Fatalf("sequenced %s: %s %v", base, key, err)
		}
		if want != text(w.fixture, "sequenced", base) {
			t.Fatalf("recorded sequence of %s", base)
		}
	}

	// testdata/typescript-approvals.json `readBack`: an unclear receipt is confirmed by the first read that
	// establishes its outcome; a confirmed one is left as it is.
	_, _ = Perform(t.Context(), w.actions, writeOf(w, actor, "read-back:1", func(w *Write[any]) { w.Mutate = sendsThenFails(errors.New("timeout")) }))
	id := ReceiptID(w.project, cstore.Publish, "read-back:1")
	readBack := func(value any) string {
		result, found, err := ReadBack(t.Context(), w.actions, id, func(context.Context) (any, bool, error) { return value, value != nil, nil }, nil)
		if err != nil {
			t.Fatal(err)
		}
		if !found {
			return "null"
		}
		return asJSON(result)
	}
	for _, step := range []struct {
		name  string
		value any
	}{{"unread", nil}, {"read", jsjson.Obj("sha", "read")}, {"again", jsjson.Obj("sha", "other")}} {
		if got, want := readBack(step.value), asJSON(at(w.fixture, "readBack", step.name)); got != want {
			t.Fatalf("read back %s: %s, want %s", step.name, got, want)
		}
	}
	object, _ := record(w.raw(t, "operations", id))
	if got, want := asJSON(object), asJSON(at(w.fixture, "readBack", "receipt")); got != want {
		t.Fatalf("read-back receipt\n got %s\nwant %s", got, want)
	}
	project := w.project
	all, _ := w.store.List(t.Context(), "operations", &project)
	want := at(w.fixture, "operations").([]any)
	if len(all) != len(want) {
		t.Fatalf("%d receipts, want %d", len(all), len(want))
	}
	for i, raw := range all {
		if object, _ := record(raw); asJSON(object) != asJSON(want[i]) {
			t.Errorf("receipt %s\n got %s\nwant %s", text(want[i], "key"), asJSON(object), asJSON(want[i]))
		}
	}
}

// After a restart only admissions older than the instant given are released, and transmitted ones stay.
func TestReleaseUnsentOperationsKeepsYoungAndTransmittedAdmissions(t *testing.T) {
	w := newWorld(t, nil)
	actor := w.actor(t)
	block := make(chan struct{})
	admitted := make(chan struct{})
	var wg sync.WaitGroup
	wg.Add(1)
	go func() {
		defer wg.Done()
		_, _ = Perform(context.Background(), w.actions, writeOf(w, actor, "pending:1", func(write *Write[any]) {
			write.Mutate = func(context.Context, func(context.Context) error) (any, error) {
				close(admitted)
				<-block
				return nil, errors.New("ended")
			}
		}))
	}()
	<-admitted
	_, _ = Perform(t.Context(), w.actions, writeOf(w, actor, "sent:1", func(w *Write[any]) { w.Mutate = sendsThenFails(errors.New("timeout")) }))
	now, _ := w.fixture.Number("now")
	released, err := ReleaseUnsentOperations(t.Context(), w.ctx, now)
	if err != nil || len(released) != 0 {
		t.Fatalf("an admission of now is younger: %d %v", len(released), err)
	}
	released, err = ReleaseUnsentOperations(t.Context(), w.ctx, math.Inf(1))
	if err != nil || len(released) != 1 {
		t.Fatalf("released %d %v", len(released), err)
	}
	operation := typed[cstore.Operation](t, "operations", released[0])
	if operation.Key != "pending:1" || operation.State != cstore.OperationStateFailed {
		t.Fatalf("released %+v", operation)
	}
	if sent := typed[cstore.Operation](t, "operations", w.raw(t, "operations", ReceiptID(w.project, cstore.Publish, "sent:1"))); sent.State != cstore.OperationStateUnknown {
		t.Fatalf("a transmitted write is %s", sent.State)
	}
	close(block)
	wg.Wait()
	// The released admission stays released: its own failure changes nothing more.
	if pending := typed[cstore.Operation](t, "operations", w.raw(t, "operations", ReceiptID(w.project, cstore.Publish, "pending:1"))); pending.Revision != operation.Revision {
		t.Fatalf("pending receipt moved to %v", pending.Revision)
	}
}

// Concurrent calls of one write send it exactly once: one call admits and sends it, and every other call
// either reads the receipt back or is refused as retryable (conflict, or outcome_unknown while reads cannot
// establish the outcome yet). The provider shows the write only once it was sent, so no read establishes an
// outcome that is not there (a read that finds it before the transmission is
// TestAReadBackOutcomeKeepsTheAdmissionFromSending).
func TestConcurrentCallsSendOnce(t *testing.T) {
	w := newWorld(t, nil)
	actor := w.actor(t)
	var mu sync.Mutex
	sent := 0
	write := writeOf(w, actor, "once:1", func(write *Write[any]) {
		write.Mutate = func(ctx context.Context, authorize func(context.Context) error) (any, error) {
			if err := authorize(ctx); err != nil {
				return nil, err
			}
			mu.Lock()
			sent++
			mu.Unlock()
			return jsjson.Obj("sha", "once"), nil
		}
		write.Reconcile = func(context.Context) (any, bool, error) {
			mu.Lock()
			defer mu.Unlock()
			if sent == 0 {
				return nil, false, nil
			}
			return jsjson.Obj("sha", "once"), true, nil
		}
	})
	outcomes := make([]string, 4)
	var wg sync.WaitGroup
	for i := range outcomes {
		wg.Add(1)
		go func() {
			defer wg.Done()
			result, err := Perform(context.Background(), w.actions, write)
			outcomes[i] = outcome(result, err)
		}()
	}
	wg.Wait()
	if sent != 1 {
		t.Fatalf("sent %d times: %v", sent, outcomes)
	}
	answered := 0
	for _, got := range outcomes {
		switch got {
		case `{"result":{"sha":"once"}}`:
			answered++
		case `{"code":"conflict","limit":false}`, `{"code":"outcome_unknown","limit":false}`:
		default:
			t.Fatalf("a concurrent call answered %s", got)
		}
	}
	if answered == 0 {
		t.Fatalf("the sending call did not answer its result: %v", outcomes)
	}
	id := ReceiptID(w.project, cstore.Publish, "once:1")
	receipt := typed[cstore.Operation](t, "operations", w.raw(t, "operations", id))
	if receipt.State != cstore.OperationStateConfirmed || !receipt.TransmissionStarted || text(w.object(t, "operations", id), "result") != `{"sha":"once"}` {
		t.Fatalf("receipt %+v", receipt)
	}
	// A later call reads the confirmed receipt back and sends nothing.
	if got := outcome(Perform(context.Background(), w.actions, write)); got != `{"result":{"sha":"once"}}` || sent != 1 {
		t.Fatalf("a later call answered %s and sent %d times", got, sent)
	}
}

// A call that finds the write admitted reads its outcome back; when reads establish it before the admitting
// call transmits, the receipt is confirmed with what they read, and the admitting call no longer owns an
// admission it may send: it sends nothing, answers conflict and leaves the confirmed receipt as it is.
func TestAReadBackOutcomeKeepsTheAdmissionFromSending(t *testing.T) {
	w := newWorld(t, nil)
	actor := w.actor(t)
	admitted := make(chan struct{})
	read := make(chan struct{})
	sent := false
	admitting := make(chan string, 1)
	go func() {
		result, err := Perform(context.Background(), w.actions, writeOf(w, actor, "read:1", func(write *Write[any]) {
			write.Mutate = func(ctx context.Context, authorize func(context.Context) error) (any, error) {
				close(admitted)
				<-read
				if err := authorize(ctx); err != nil {
					return nil, err
				}
				sent = true
				return jsjson.Obj("sha", "sent"), nil
			}
		}))
		admitting <- outcome(result, err)
	}()
	<-admitted
	reader := writeOf(w, actor, "read:1", func(write *Write[any]) {
		write.Mutate = func(context.Context, func(context.Context) error) (any, error) {
			t.Error("a call that found the write admitted sent it")
			return nil, nil
		}
		write.Reconcile = reads(jsjson.Obj("sha", "read"))
	})
	if got := outcome(Perform(context.Background(), w.actions, reader)); got != `{"result":{"sha":"read"}}` {
		t.Fatalf("the reading call answered %s", got)
	}
	id := ReceiptID(w.project, cstore.Publish, "read:1")
	confirmed := w.object(t, "operations", id)
	close(read)
	if got := <-admitting; got != `{"code":"conflict","limit":false}` || sent {
		t.Fatalf("the admitting call answered %s, sent %v", got, sent)
	}
	if after := w.object(t, "operations", id); asJSON(after) != asJSON(confirmed) || text(after, "state") != string(cstore.OperationStateConfirmed) ||
		text(after, "result") != `{"sha":"read"}` {
		t.Fatalf("receipt\n got %s\nwant %s", asJSON(after), asJSON(confirmed))
	}
}
