package store

import (
	"context"
	"errors"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
)

// The lease behavior tests/support/leases.ts models for the dispatcher and control-step tests
// (tests/control-steps.test.ts, tests/dispatch-*.test.ts), checked against the canonical store itself.

func TestLeaseGenerationsFenceEarlierHolders(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	first := must(s.AcquireLease(ctx, "controller", "one", 1000, 100))(t)
	if first == nil || *first != (Lease{Name: "controller", Owner: "one", Generation: 1, ExpiresAt: 1100}) {
		t.Fatalf("first = %+v", first)
	}
	// Another owner waits while the lease is unexpired; the holder takes it again with the next generation.
	if other := must(s.AcquireLease(ctx, "controller", "two", 1099, 100))(t); other != nil {
		t.Fatalf("another owner took a held lease: %+v", other)
	}
	again := must(s.AcquireLease(ctx, "controller", "one", 1050, 100))(t)
	if again == nil || again.Generation != 2 || again.ExpiresAt != 1150 {
		t.Fatalf("again = %+v", again)
	}
	wantCode(t, s.AssertLease(ctx, *first, 1060), domain.NotReady)
	if renewed := must(s.RenewLease(ctx, *first, 1060, 100))(t); renewed != nil {
		t.Fatalf("an earlier generation renewed: %+v", renewed)
	}
	renewed := must(s.RenewLease(ctx, *again, 1100, 100))(t)
	if renewed == nil || *renewed != (Lease{Name: "controller", Owner: "one", Generation: 2, ExpiresAt: 1200}) {
		t.Fatalf("renewed = %+v", renewed)
	}
	// An expired lease cannot be renewed; another owner takes it with the next generation.
	if late := must(s.RenewLease(ctx, *renewed, 1200, 100))(t); late != nil {
		t.Fatalf("an expired lease renewed: %+v", late)
	}
	taken := must(s.AcquireLease(ctx, "controller", "two", 1200, 100))(t)
	if taken == nil || taken.Generation != 3 || taken.Owner != "two" {
		t.Fatalf("taken = %+v", taken)
	}
	if err := s.AssertLease(ctx, *taken, 1299); err != nil {
		t.Fatal(err)
	}
	wantCode(t, s.AssertLease(ctx, *taken, 1300), domain.NotReady)
}

func TestReleasingALeaseKeepsItsGeneration(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	held := must(s.AcquireLease(ctx, "background", "one", 0, 60_000))(t)
	// Releasing someone else's generation changes nothing.
	if err := s.ReleaseLease(ctx, Lease{Name: "background", Owner: "one", Generation: 9}); err != nil {
		t.Fatal(err)
	}
	if err := s.AssertLease(ctx, *held, 1); err != nil {
		t.Fatal(err)
	}
	if err := s.ReleaseLease(ctx, *held); err != nil {
		t.Fatal(err)
	}
	wantCode(t, s.AssertLease(ctx, *held, 1), domain.NotReady)
	next := must(s.AcquireLease(ctx, "background", "two", 1, 60_000))(t)
	if next == nil || next.Generation != held.Generation+1 {
		t.Fatalf("next = %+v after %+v", next, held)
	}
	// Leases are kept by name: another lease starts its own generations.
	controller := must(s.AcquireLease(ctx, "controller", "two", 1, 60_000))(t)
	if controller == nil || controller.Generation != 1 {
		t.Fatalf("controller = %+v", controller)
	}
}

func TestLeaseGuardRefusesWritesOnceTheLeaseIsLost(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	wantCode(t, s.AssertControl(ctx), domain.NotReady)
	lease := must(s.AcquireLease(ctx, "controller", "pass", 0, 100))(t)
	now := int64(50)
	s.SetLeaseGuard(func(ctx context.Context) error { return s.AssertLease(ctx, *lease, now) })
	if err := s.AssertControl(ctx); err != nil {
		t.Fatal(err)
	}
	must(put(ctx, s, "users", user("0"), 0))(t)
	// The guard runs again before the commit: a lease lost during the operation refuses the whole transaction.
	err := s.Atomic(ctx, func(ctx context.Context) error {
		current, err := s.Require(ctx, "users", "owner")
		if err != nil {
			return err
		}
		if _, err := s.Put(ctx, "users", with(t, current, map[string]any{"name": "late"}), revisionOf(t, current)); err != nil {
			return err
		}
		now = 100
		return nil
	})
	wantCode(t, err, domain.NotReady)
	if name := nameOf(t, must(s.Require(ctx, "users", "owner"))(t)); name != "0" {
		t.Fatalf("name = %s", name)
	}
	// Lease operations do not depend on the guard they feed.
	if renewed := must(s.RenewLease(ctx, *lease, 100, 100))(t); renewed != nil {
		t.Fatal("renewed an expired lease")
	}
	if _, err := s.AcquireLease(ctx, "controller", "next", 100, 100); err != nil {
		t.Fatal(err)
	}
	s.StopAdmission()
	now = 0
	wantCode(t, s.AssertControl(ctx), domain.NotReady)
}

func TestStepChecksRunInsideEveryGuardedTransaction(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	var order []string
	step := WithinStep(ctx, func(ctx context.Context) error {
		if _, err := s.requireTransaction(ctx); err != nil {
			return err
		}
		order = append(order, "step")
		return nil
	})
	narrower := WithinNarrowerStep(step, func(context.Context) error {
		order = append(order, "part")
		return nil
	})
	must(put(narrower, s, "users", user("0"), 0))(t)
	if len(order) != 2 || order[0] != "step" || order[1] != "part" {
		t.Fatalf("checks = %v", order)
	}
	stopped := errors.New("superseded")
	refusing := WithinStep(ctx, func(context.Context) error { return stopped })
	if _, err := put(refusing, s, "users", user("1"), 1); !errors.Is(err, stopped) {
		t.Fatalf("put under a refusing step = %v", err)
	}
	if _, err := put(WithinNarrowerStep(refusing, func(context.Context) error { return nil }), s, "users", user("1"), 1); !errors.Is(err, stopped) {
		t.Fatalf("put under a narrower step of a refusing one = %v", err)
	}
	// Work outside the step and the store's own lease transactions skip the step's check.
	must(put(OutsideStep(refusing), s, "users", user("1"), 1))(t)
	if _, err := s.AcquireLease(refusing, "controller", "one", 0, 100); err != nil {
		t.Fatal(err)
	}
}
