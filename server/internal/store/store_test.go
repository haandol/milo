package store

import (
	"context"
	"encoding/json"
	"errors"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5/pgconn"
)

// Ported from tests/postgres-store.test.ts; each test names the TypeScript case it keeps.

func user(name string) json.RawMessage {
	value, _ := json.Marshal(map[string]any{
		"id": "owner", "projectId": "installation", "revision": 0, "createdAt": 1, "updatedAt": 1,
		"name": name, "operator": true, "enabled": true,
	})
	return value
}

func fields(t *testing.T, value json.RawMessage) map[string]any {
	t.Helper()
	var decoded map[string]any
	if err := json.Unmarshal(value, &decoded); err != nil {
		t.Fatal(err)
	}
	return decoded
}

func with(t *testing.T, value json.RawMessage, changes map[string]any) json.RawMessage {
	t.Helper()
	decoded := fields(t, value)
	for key, change := range changes {
		decoded[key] = change
	}
	encoded, _ := json.Marshal(decoded)
	return encoded
}

func revisionOf(t *testing.T, value json.RawMessage) int64 {
	t.Helper()
	return int64(fields(t, value)["revision"].(float64))
}

func nameOf(t *testing.T, value json.RawMessage) string {
	t.Helper()
	name, _ := fields(t, value)["name"].(string)
	return name
}

func put(ctx context.Context, s *Store, kind Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	var stored json.RawMessage
	err := s.Atomic(ctx, func(ctx context.Context) (err error) {
		stored, err = s.Put(ctx, kind, value, expected)
		return err
	})
	return stored, err
}

// must returns the value of a call that must not fail: must(call())(t).
func must[T any](value T, err error) func(t *testing.T) T {
	return func(t *testing.T) T {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		return value
	}
}

func increment(t *testing.T, s *Store, pause time.Duration) func(ctx context.Context) error {
	return func(ctx context.Context) error {
		current, err := s.Require(ctx, "users", "owner")
		if err != nil {
			return err
		}
		time.Sleep(pause)
		number, _ := strconv.Atoi(nameOf(t, current))
		if _, err := s.Put(ctx, "users", with(t, current, map[string]any{"name": strconv.Itoa(number + 1)}), revisionOf(t, current)); err != nil {
			return err
		}
		return s.Audit(ctx, "installation", "owner", "increment", "owner", 2)
	}
}

// "survives an idle database disconnection while preserving active query failures"
func TestReportsAQueryFailureAndSurvivesAnIdleDisconnection(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, true)
	d.searchPath = d.schema // public may hold an installation's own tables
	s := d.store()
	var pgErr *pgconn.PgError
	if err := s.Open(ctx); !errors.As(err, &pgErr) || pgErr.Code != "42P01" {
		t.Fatalf("Open on a schema without the canonical tables = %v, want the database's own failure", err)
	}
	d.createTables()
	if err := s.Open(ctx); err != nil {
		t.Fatal(err)
	}
	// The database ends the store's idle connection; the store keeps working with a new one.
	var ended int
	if err := d.admin.QueryRow(ctx, "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE application_name=$1", d.schema).Scan(&ended); err != nil || ended == 0 {
		t.Fatalf("ended %d idle connections: %v", ended, err)
	}
	time.Sleep(1100 * time.Millisecond) // past the pool's idle liveness check
	if err := s.Open(ctx); err != nil {
		t.Fatalf("Open after an idle disconnection = %v", err)
	}
}

// "commits document/history/audit together and rolls back a failed transition"
func TestCommitsDocumentHistoryAndAuditTogetherAndRollsBackAFailedTransition(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		if _, err := s.Put(ctx, "users", user("0"), 0); err != nil {
			return err
		}
		return s.Audit(ctx, "installation", "owner", "created", "owner", 1)
	}); err != nil {
		t.Fatal(err)
	}
	before := must(s.Require(ctx, "users", "owner"))(t)
	injected := errors.New("injected failure")
	err := s.Atomic(ctx, func(ctx context.Context) error {
		if _, err := s.Put(ctx, "users", with(t, before, map[string]any{"name": "rejected"}), revisionOf(t, before)); err != nil {
			return err
		}
		if err := s.Audit(ctx, "installation", "owner", "changed", "owner", 2); err != nil {
			return err
		}
		return injected
	})
	if !errors.Is(err, injected) {
		t.Fatalf("Atomic = %v, want the injected failure", err)
	}
	if got := must(s.Require(ctx, "users", "owner"))(t); string(got) != string(before) {
		t.Fatalf("document = %s, want %s", got, before)
	}
	if revisions := must(s.Revisions(ctx, "users", "owner", "installation", 0, RevisionPageSize))(t); len(revisions) != 1 {
		t.Fatalf("revisions = %d", len(revisions))
	}
	if history := must(s.History(ctx, "installation", 0, PageSize))(t); len(history) != 1 {
		t.Fatalf("history = %d", len(history))
	}
	_, err = put(ctx, s, "users", with(t, before, map[string]any{"name": "stale"}), 99)
	wantCode(t, err, domain.Conflict)
	if got := must(s.Require(ctx, "users", "owner"))(t); string(got) != string(before) {
		t.Fatalf("document = %s after a stale write", got)
	}
}

// "continues the revision history of a removed and re-created membership"
func TestContinuesTheRevisionHistoryOfARecreatedMembership(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	membership := json.RawMessage(`{"id":"membership","projectId":"project","revision":0,"createdAt":1,"updatedAt":1,"userId":"member","role":"contributor"}`)
	must(put(ctx, s, "memberships", membership, 0))(t)
	if err := s.Atomic(ctx, func(ctx context.Context) error { return s.RemoveMembership(ctx, "membership") }); err != nil {
		t.Fatal(err)
	}
	again := must(put(ctx, s, "memberships", with(t, membership, map[string]any{"role": "viewer"}), 0))(t)
	if revisionOf(t, again) != 2 {
		t.Fatalf("re-created revision = %d, want 2", revisionOf(t, again))
	}
	var roles []string
	for _, revision := range must(s.Revisions(ctx, "memberships", "membership", "project", 0, RevisionPageSize))(t) {
		roles = append(roles, fields(t, revision)["role"].(string))
	}
	if strings.Join(roles, ",") != "contributor,viewer" {
		t.Fatalf("roles = %v", roles)
	}
	_, err := put(ctx, s, "memberships", membership, 0)
	wantCode(t, err, domain.Conflict)
	if got := must(s.Require(ctx, "memberships", "membership"))(t); string(got) != string(again) {
		t.Fatalf("membership = %s", got)
	}
}

// "serializes concurrent read-modify-write operations across independent connections"
func TestSerializesConcurrentReadModifyWriteAcrossConnections(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, false)
	first, second := d.store(), d.store()
	must(put(ctx, first, "users", user("0"), 0))(t)
	var group sync.WaitGroup
	failures := make(chan error, 2)
	for _, s := range []*Store{first, second} {
		group.Go(func() { failures <- s.Atomic(ctx, increment(t, s, 20*time.Millisecond)) })
	}
	group.Wait()
	close(failures)
	for err := range failures {
		if err != nil {
			t.Fatal(err)
		}
	}
	if name := nameOf(t, must(first.Require(ctx, "users", "owner"))(t)); name != "2" {
		t.Fatalf("name = %s, want 2", name)
	}
	if history := must(first.History(ctx, "installation", 0, PageSize))(t); len(history) != 2 {
		t.Fatalf("history = %d", len(history))
	}
}

// "queues same-instance writers without exhausting their database retry allowance and preserves stale-revision
// rejection"
func TestQueuesSameInstanceWriters(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	must(put(ctx, s, "users", user("0"), 0))(t)
	var group sync.WaitGroup
	failures := make(chan error, 6)
	for range 6 {
		group.Go(func() { failures <- s.Atomic(ctx, increment(t, s, 100*time.Millisecond)) })
	}
	group.Wait()
	close(failures)
	for err := range failures {
		if err != nil {
			t.Fatal(err)
		}
	}
	current := must(s.Require(ctx, "users", "owner"))(t)
	if nameOf(t, current) != "6" {
		t.Fatalf("name = %s, want 6", nameOf(t, current))
	}
	if history := must(s.History(ctx, "installation", 0, PageSize))(t); len(history) != 6 {
		t.Fatalf("history = %d", len(history))
	}
	_, err := put(ctx, s, "users", with(t, current, map[string]any{"name": "stale"}), 1)
	wantCode(t, err, domain.Conflict)
	must(put(ctx, s, "users", with(t, current, map[string]any{"name": "next"}), revisionOf(t, current)))(t)
	if name := nameOf(t, must(s.Require(ctx, "users", "owner"))(t)); name != "next" {
		t.Fatalf("name = %s", name)
	}
}

// "admits one controller and rejects writes from an expired lease generation"
func TestAdmitsOneControllerAndRejectsAnExpiredGeneration(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, false)
	first, second := d.store(), d.store()
	var group sync.WaitGroup
	leases := make([]*Lease, 2)
	for i, s := range []*Store{first, second} {
		group.Go(func() {
			lease, err := s.AcquireLease(ctx, "controller", []string{"one", "two"}[i], 100, 100)
			if err != nil {
				t.Error(err)
			}
			leases[i] = lease
		})
	}
	group.Wait()
	if (leases[0] == nil) == (leases[1] == nil) {
		t.Fatalf("leases = %v, want exactly one", leases)
	}
	winner, loser, old := first, second, leases[0]
	if old == nil {
		winner, loser, old = second, first, leases[1]
	}
	next := must(loser.AcquireLease(ctx, "controller", "replacement", 201, 100))(t)
	if next == nil || next.Generation != old.Generation+1 {
		t.Fatalf("replacement = %+v after %+v", next, old)
	}
	winner.SetLeaseGuard(func(ctx context.Context) error { return winner.AssertLease(ctx, *old, 202) })
	_, err := put(ctx, winner, "users", user("0"), 0)
	wantCode(t, err, domain.NotReady)
	if got := must(loser.Get(ctx, "users", "owner"))(t); got != nil {
		t.Fatalf("the refused write is stored: %s", got)
	}
	winner.SetLeaseGuard(nil)
	if err := winner.ReleaseLease(ctx, *old); err != nil {
		t.Fatal(err)
	}
	if err := loser.AssertLease(ctx, *next, 202); err != nil {
		t.Fatalf("the stale holder's release ended the replacement's lease: %v", err)
	}
}

// "refuses a late step's write once a new conductor was recorded after the step's own check"
func TestRefusesALateStepWriteAfterANewConductor(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, false)
	late, dispatcher := d.store(), d.store()
	// The document stands in for a run whose conductor is named by `name`.
	must(put(ctx, late, "users", user("conductor-old"), 0))(t)
	superseded := false
	guard := func(ctx context.Context) error {
		current, err := late.Get(ctx, "users", "owner")
		if err != nil {
			return err
		}
		if current == nil || nameOf(t, current) != "conductor-old" {
			return domain.NewError(domain.Conflict)
		}
		if superseded {
			return nil
		}
		superseded = true
		// Another process records a new conductor while the late step's transaction is open.
		return dispatcher.Atomic(ctx, func(ctx context.Context) error {
			run, err := dispatcher.Require(ctx, "users", "owner")
			if err != nil {
				return err
			}
			_, err = dispatcher.Put(ctx, "users", with(t, run, map[string]any{"name": "conductor-new"}), revisionOf(t, run))
			return err
		})
	}
	err := late.Atomic(WithinStep(ctx, guard), func(ctx context.Context) error {
		run, err := late.Require(ctx, "users", "owner")
		if err != nil {
			return err
		}
		_, err = late.Put(ctx, "users", with(t, run, map[string]any{"name": "late-result"}), revisionOf(t, run))
		return err
	})
	wantCode(t, err, domain.Conflict)
	if name := nameOf(t, must(dispatcher.Require(ctx, "users", "owner"))(t)); name != "conductor-new" {
		t.Fatalf("name = %s", name)
	}
}

// "preserves encrypted credentials and redaction while denying another project"
func TestKeepsCredentialsSealedAndDeniesAnotherProject(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		return s.SaveSecret(ctx, "one", "credential", Credential{Token: "postgres-secret-sentinel"})
	}); err != nil {
		t.Fatal(err)
	}
	if got := must(s.Secret(ctx, "one", "credential"))(t); got.Token != "postgres-secret-sentinel" || got.Username != nil || got.WebhookSecret != nil {
		t.Fatalf("secret = %+v", got)
	}
	_, err := s.Secret(ctx, "two", "credential")
	wantCode(t, err, domain.NotReady)
	if got := must(s.Redact(ctx, "one", "value postgres-secret-sentinel"))(t); got != "value [redacted]" {
		t.Fatalf("redacted = %q", got)
	}
	if owner := must(s.SecretOwner(ctx, "credential"))(t); owner != "one" {
		t.Fatalf("owner = %s", owner)
	}
	_, err = s.SecretOwner(ctx, "missing")
	wantCode(t, err, domain.NotReady)
	var sealed string
	if err := s.pool.QueryRow(ctx, "SELECT sealed FROM secrets").Scan(&sealed); err != nil {
		t.Fatal(err)
	}
	if strings.Contains(sealed, "postgres-secret-sentinel") {
		t.Fatal("the stored credential is not sealed")
	}
}
