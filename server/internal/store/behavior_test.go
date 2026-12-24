package store

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/domain"
)

// Behavior of the TypeScript PostgresStore the TypeScript tests leave unpinned, kept here so the Go store
// cannot drift from it.

type memoryBlobs struct {
	mu      sync.Mutex
	objects map[string][]byte
}

func (b *memoryBlobs) Write(_ context.Context, body []byte) (BodyBlob, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	digest := sha256Hex(body)
	key := "canonical/" + digest + ".json"
	b.objects[key] = append([]byte(nil), body...)
	return BodyBlob{Key: key, SHA256: digest, Bytes: int64(len(body))}, nil
}

func (b *memoryBlobs) Read(_ context.Context, reference BodyBlob) ([]byte, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	body, ok := b.objects[reference.Key]
	if !ok {
		return nil, errors.New("missing blob")
	}
	return body, nil
}

func document(id, project string) json.RawMessage {
	return json.RawMessage(fmt.Sprintf(`{"id":%q,"projectId":%q,"revision":0}`, id, project))
}

func ids(t *testing.T, values []json.RawMessage) []string {
	t.Helper()
	var result []string
	for _, value := range values {
		result = append(result, fields(t, value)["id"].(string))
	}
	return result
}

func TestRequiresAKeyAndAConnection(t *testing.T) {
	ctx := context.Background()
	_, err := New(ctx, Options{EncryptionKey: "11", URL: localDatabaseURL})
	wantCode(t, err, domain.NotReady)
	_, err = New(ctx, Options{EncryptionKey: testKey})
	wantCode(t, err, domain.NotReady)
	_, err = New(ctx, Options{EncryptionKey: testKey, Mode: ModeDSQL, URL: localDatabaseURL})
	wantCode(t, err, domain.NotReady)
}

func TestPagesDocumentsInIDOrder(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for i := range PageSize + 5 {
			project := "one"
			if i%2 == 1 {
				project = "two"
			}
			if _, err := s.Put(ctx, "runs", document(fmt.Sprintf("run-%03d", i), project), 0); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	one := "one"
	page := must(s.Page(ctx, "runs", &one, "run-004", 2))(t)
	if got := strings.Join(ids(t, page), ","); got != "run-006,run-008" {
		t.Fatalf("page = %s", got)
	}
	if got := strings.Join(ids(t, must(s.Page(ctx, "runs", nil, "run-004", 2))(t)), ","); got != "run-005,run-006" {
		t.Fatalf("page of every project = %s", got)
	}
	for _, limit := range []int{0, -1, PageSize + 1} {
		_, err := s.Page(ctx, "runs", nil, "", limit)
		wantCode(t, err, domain.InvalidInput)
	}
	all := must(s.List(ctx, "runs", nil))(t)
	if len(all) != PageSize+5 || ids(t, all)[PageSize] != fmt.Sprintf("run-%03d", PageSize) {
		t.Fatalf("list = %d documents", len(all))
	}
	if count := len(must(s.List(ctx, "runs", &one))(t)); count != (PageSize+6)/2 {
		t.Fatalf("project list = %d documents", count)
	}
	if value := must(s.Get(ctx, "runs", "missing"))(t); value != nil {
		t.Fatalf("get missing = %s", value)
	}
	_, err := s.Require(ctx, "runs", "missing")
	wantCode(t, err, domain.NotFound)
}

func TestStoresTheBodyAsGivenWithItsRevision(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	given := json.RawMessage(`{"id":"r","projectId":"p","title":"<b>& 😀","revision":5,"nested":{"revision":1}}`)
	stored := must(put(ctx, s, "runs", given, 0))(t)
	want := `{"id":"r","projectId":"p","title":"<b>& 😀","revision":1,"nested":{"revision":1}}`
	if string(stored) != want {
		t.Fatalf("stored = %s", stored)
	}
	var raw string
	if err := s.pool.QueryRow(ctx, "SELECT body FROM documents WHERE id='r'").Scan(&raw); err != nil || raw != want {
		t.Fatalf("row body = %s, %v", raw, err)
	}
	if got := must(s.Get(ctx, "runs", "r"))(t); string(got) != want {
		t.Fatalf("read = %s", got)
	}
	// A document of another project is not changed under that project's id.
	_, err := put(ctx, s, "runs", document("r", "other"), 1)
	wantCode(t, err, domain.Conflict)
	_, err = put(ctx, s, "runs", json.RawMessage(`{"id":"r"}`), 1)
	wantCode(t, err, domain.InvalidInput)
}

func TestKeepsLargeBodiesInTheCanonicalBlobs(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, false)
	blobs := &memoryBlobs{objects: map[string][]byte{}}
	s := d.store(func(o *Options) { o.Blobs = blobs })
	large := json.RawMessage(`{"id":"large","projectId":"p","text":"` + strings.Repeat("x", InlineBodyBytes) + `"}`)
	stored := must(put(ctx, s, "runs", large, 0))(t)
	var raw string
	if err := s.pool.QueryRow(ctx, "SELECT body FROM documents WHERE id='large'").Scan(&raw); err != nil {
		t.Fatal(err)
	}
	digest := sha256Hex(stored)
	if want := fmt.Sprintf(`milo:blob:{"key":"canonical/%s.json","sha256":"%s","bytes":%d}`, digest, digest, len(stored)); raw != want {
		t.Fatalf("row body = %s, want %s", raw, want)
	}
	if got := must(s.Get(ctx, "runs", "large"))(t); string(got) != string(stored) {
		t.Fatal("the blob body reads back differently")
	}
	if revisions := must(s.Revisions(ctx, "runs", "large", "p", 0, 1))(t); string(revisions[0]) != string(stored) {
		t.Fatal("the blob revision reads back differently")
	}
	// A blob that does not match its reference is not trusted; a store without blobs cannot read one.
	blobs.objects["canonical/"+digest+".json"] = append([]byte(`{"id":"large"} `), stored[15:]...)
	_, err := s.Get(ctx, "runs", "large")
	wantCode(t, err, domain.NotReady)
	_, err = d.store().Get(ctx, "runs", "large")
	wantCode(t, err, domain.NotReady)
	// Without blobs PostgreSQL keeps a large body inline; DSQL refuses it.
	inline := d.store()
	other := json.RawMessage(strings.Replace(string(large), `"large"`, `"inline"`, 1))
	must(put(ctx, inline, "runs", other, 0))(t)
	if err := s.pool.QueryRow(ctx, "SELECT body FROM documents WHERE id='inline'").Scan(&raw); err != nil || strings.HasPrefix(raw, blobMarker) {
		t.Fatalf("inline body = %.40s, %v", raw, err)
	}
	dsql := d.store(func(o *Options) { o.Mode = ModeDSQL })
	_, err = put(ctx, dsql, "runs", json.RawMessage(strings.Replace(string(large), `"large"`, `"dsql"`, 1)), 0)
	wantCode(t, err, domain.NotReady)
	small := must(put(ctx, dsql, "runs", document("small", "p"), 0))(t)
	if revisionOf(t, small) != 1 {
		t.Fatalf("small = %s", small)
	}
}

func TestWritesNeedATransaction(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	_, err := s.Put(ctx, "users", user("0"), 0)
	wantCode(t, err, domain.InternalError)
	wantCode(t, s.Audit(ctx, "p", "a", "x", "t", 1), domain.InternalError)
	wantCode(t, s.SaveSecret(ctx, "p", "c", Credential{Token: "secret-token"}), domain.InternalError)
	wantCode(t, s.AddToken(ctx, "a-session-token", "owner", nil), domain.InternalError)
	wantCode(t, s.RemoveMembership(ctx, "m"), domain.InternalError)
	// A context whose transaction ended cannot be used again.
	var ended context.Context
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		ended = ctx
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	_, err = s.Get(ended, "users", "owner")
	wantCode(t, err, domain.InternalError)
	wantCode(t, s.Atomic(ended, func(context.Context) error { return nil }), domain.InternalError)
}

func TestNestedTransactionsJoinTheirParent(t *testing.T) {
	ctx := testContext(t)
	d := newDatabase(t, false)
	s, other := d.store(), d.store()
	injected := errors.New("injected")
	err := s.Atomic(ctx, func(ctx context.Context) error {
		if err := s.Atomic(ctx, func(ctx context.Context) error {
			_, err := s.Put(ctx, "users", user("0"), 0)
			return err
		}); err != nil {
			return err
		}
		// The transaction is this store's own: another store does not read through it.
		if value, err := other.Get(ctx, "users", "owner"); err != nil || value != nil {
			return fmt.Errorf("another store read the uncommitted write: %s, %v", value, err)
		}
		return injected
	})
	if !errors.Is(err, injected) {
		t.Fatal(err)
	}
	if value := must(s.Get(ctx, "users", "owner"))(t); value != nil {
		t.Fatal("the nested write outlived its parent's rollback")
	}
}

// retries records the waits a store asks for between attempts instead of sleeping: bounds are the limits it
// drew each wait below, waits the waits it asked for (each draw is the largest the bound allows).
type retries struct {
	bounds []time.Duration
	waits  []time.Duration
}

func (r *retries) record(s *Store) {
	s.jitter = func(n int64) int64 {
		r.bounds = append(r.bounds, time.Duration(n))
		return n - 1
	}
	s.wait = func(ctx context.Context, d time.Duration) error {
		r.waits = append(r.waits, d)
		return ctx.Err()
	}
}

func TestRetryWaitsBackOffExponentiallyUpToTheirCap(t *testing.T) {
	t.Parallel()
	var bounds []time.Duration
	jitter := func(n int64) int64 {
		bounds = append(bounds, time.Duration(n))
		return n / 2
	}
	var waits []time.Duration
	for attempt := range 7 {
		waits = append(waits, retryWait(attempt, jitter))
	}
	want := []time.Duration{25, 50, 100, 200, 400, 400, 400}
	for i := range want {
		want[i] *= time.Millisecond
	}
	if fmt.Sprint(bounds) != fmt.Sprint(want) {
		t.Fatalf("bounds = %v, want %v", bounds, want)
	}
	for i, wait := range waits {
		if wait != want[i]/2 {
			t.Fatalf("wait %d = %v, want the draw %v", i, wait, want[i]/2)
		}
	}
	if retryWait(1000, func(n int64) int64 { return n - 1 }) >= retryCap {
		t.Fatal("a late attempt waits past the cap")
	}
}

func TestGivesUpAfterItsSerializationConflictAttempts(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t, false)
	s, other := d.store(), d.store()
	must(put(ctx, s, "users", user("0"), 0))(t)
	var r retries
	r.record(s)
	attempts := 0
	// Each attempt, another writer moves the fence after this transaction's snapshot.
	s.SetLeaseGuard(func(ctx context.Context) error {
		attempts++
		_, err := other.AcquireLease(context.Background(), fmt.Sprintf("lease-%d", attempts), "other", 0, 1)
		return err
	})
	err := s.Atomic(ctx, func(ctx context.Context) error {
		_, err := s.Put(ctx, "users", user("1"), 1)
		return err
	})
	wantCode(t, err, domain.Conflict)
	if attempts != transactionAttempts || transactionAttempts != 5 {
		t.Fatalf("attempts = %d, want 5", attempts)
	}
	// It waits between attempts, not after the last one, each wait a draw below a doubling bound.
	want := []time.Duration{25 * time.Millisecond, 50 * time.Millisecond, 100 * time.Millisecond, 200 * time.Millisecond}
	if fmt.Sprint(r.bounds) != fmt.Sprint(want) || len(r.waits) != len(want) {
		t.Fatalf("bounds = %v, waits = %v, want bounds %v", r.bounds, r.waits, want)
	}
	for i, wait := range r.waits {
		if wait != want[i]-1 {
			t.Fatalf("wait %d = %v, want %v", i, wait, want[i]-1)
		}
	}
	s.SetLeaseGuard(nil)
	if name := nameOf(t, must(s.Require(ctx, "users", "owner"))(t)); name != "0" {
		t.Fatalf("name = %s", name)
	}
}

func TestCommitsOnceAfterALostConflict(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t, false)
	s, other := d.store(), d.store()
	must(put(ctx, s, "users", user("0"), 0))(t)
	var r retries
	r.record(s)
	checks := 0
	// Only the first attempt loses: at its first guard check another writer moves the fence after its snapshot.
	// (A guarded attempt checks before its writes and again before it commits.)
	s.SetLeaseGuard(func(ctx context.Context) error {
		checks++
		if checks > 1 {
			return nil
		}
		_, err := other.AcquireLease(context.Background(), "lease", "other", 0, 1)
		return err
	})
	runs := 0
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		runs++
		_, err := s.Put(ctx, "users", user("1"), 1)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	s.SetLeaseGuard(nil)
	if checks != 3 || runs != 1 || len(r.waits) != 1 {
		t.Fatalf("guard checks = %d, operation runs = %d, waits = %v", checks, runs, r.waits)
	}
	stored := must(s.Require(ctx, "users", "owner"))(t)
	if name, revision := nameOf(t, stored), revisionOf(t, stored); name != "1" || revision != 2 {
		t.Fatalf("name = %s, revision = %d, want the one write at revision 2", name, revision)
	}
}

func TestDoesNotRetryAFailureOtherThanAConflict(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	var r retries
	r.record(s)
	injected := errors.New("injected")
	runs := 0
	err := s.Atomic(ctx, func(ctx context.Context) error {
		runs++
		if _, err := s.Put(ctx, "users", user("0"), 0); err != nil {
			return err
		}
		return injected
	})
	if !errors.Is(err, injected) || runs != 1 || len(r.waits) != 0 {
		t.Fatalf("err = %v, operation runs = %d, waits = %v", err, runs, r.waits)
	}
	if value := must(s.Get(ctx, "users", "owner"))(t); value != nil {
		t.Fatal("the failed transaction's write was kept")
	}
}

func TestStopsRetryingWhenItsContextEndsDuringAWait(t *testing.T) {
	t.Parallel()
	ctx, cancel := context.WithCancel(testContext(t))
	d := newDatabase(t, false)
	s, other := d.store(), d.store()
	must(put(ctx, s, "users", user("0"), 0))(t)
	attempts := 0
	s.SetLeaseGuard(func(ctx context.Context) error {
		attempts++
		_, err := other.AcquireLease(context.Background(), fmt.Sprintf("lease-%d", attempts), "other", 0, 1)
		return err
	})
	s.jitter = func(n int64) int64 { return n - 1 }
	s.wait = func(ctx context.Context, _ time.Duration) error {
		cancel()
		return sleep(ctx, time.Hour)
	}
	err := s.Atomic(ctx, func(ctx context.Context) error {
		_, err := s.Put(ctx, "users", user("1"), 1)
		return err
	})
	if !errors.Is(err, context.Canceled) || attempts != 1 {
		t.Fatalf("err = %v, attempts = %d", err, attempts)
	}
	s.SetLeaseGuard(nil)
	if name := nameOf(t, must(s.Require(context.Background(), "users", "owner"))(t)); name != "0" {
		t.Fatalf("name = %s", name)
	}
}

func TestAuditSequenceAndPages(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	for round := range 3 {
		if err := s.Atomic(ctx, func(ctx context.Context) error {
			for _, project := range []string{"one", "two"} {
				if err := s.Audit(ctx, project, "actor", fmt.Sprintf("act-%d", round), "target", int64(round)); err != nil {
					return err
				}
			}
			return nil
		}); err != nil {
			t.Fatal(err)
		}
	}
	history := must(s.History(ctx, "one", 1, PageSize))(t)
	if len(history) != 2 || history[0] != (AuditEntry{Sequence: 3, ActorID: "actor", Action: "act-1", TargetID: "target", At: 1}) || history[1].Sequence != 5 {
		t.Fatalf("history = %+v", history)
	}
	recent := must(s.RecentHistory(ctx, "two", 2))(t)
	if len(recent) != 2 || recent[0].Sequence != 6 || recent[1].Sequence != 4 {
		t.Fatalf("recent = %+v", recent)
	}
	if empty := must(s.History(ctx, "none", 0, 1))(t); empty == nil || len(empty) != 0 {
		t.Fatalf("empty history = %#v", empty)
	}
	for _, call := range []func() error{
		func() error { _, err := s.History(ctx, "one", -1, 1); return err },
		func() error { _, err := s.History(ctx, "one", 0, PageSize+1); return err },
		func() error { _, err := s.RecentHistory(ctx, "one", 0); return err },
		func() error { _, err := s.Revisions(ctx, "users", "owner", "installation", -1, 1); return err },
		func() error { _, err := s.Revisions(ctx, "users", "owner", "installation", 0, 0); return err },
	} {
		wantCode(t, call(), domain.InvalidInput)
	}
}

func TestSessionTokens(t *testing.T) {
	ctx := testContext(t)
	s := newDatabase(t, false).store()
	expires := int64(1000)
	disabled := with(t, user("off"), map[string]any{"id": "disabled", "enabled": false})
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for _, value := range []json.RawMessage{user("Operator"), disabled} {
			if _, err := s.Put(ctx, "users", value, 0); err != nil {
				return err
			}
		}
		if err := s.AddToken(ctx, "session-without-end", "owner", nil); err != nil {
			return err
		}
		if err := s.AddToken(ctx, "session-until-1000", "owner", &expires); err != nil {
			return err
		}
		return s.AddToken(ctx, "disabled-session", "disabled", nil)
	}); err != nil {
		t.Fatal(err)
	}
	var stored string
	if err := s.pool.QueryRow(ctx, "SELECT hash FROM tokens WHERE user_id='owner' AND expires_at IS NULL").Scan(&stored); err != nil || stored != sha256Hex([]byte("session-without-end")) {
		t.Fatalf("stored hash = %s, %v", stored, err)
	}
	if got := must(s.Authenticate(ctx, "session-without-end", 1<<40))(t); got == nil || nameOf(t, got) != "Operator" {
		t.Fatalf("authenticate = %s", got)
	}
	if got := must(s.Authenticate(ctx, "session-until-1000", 999))(t); got == nil {
		t.Fatal("an unexpired token was refused")
	}
	for _, token := range []string{"session-until-1000", "disabled-session", "unknown-session", ""} {
		if got := must(s.Authenticate(ctx, token, 1000))(t); got != nil {
			t.Fatalf("authenticate(%q) = %s", token, got)
		}
	}
	// The length limit counts UTF-16 code units, as the TypeScript store does.
	long := strings.Repeat("😀", 4097)
	if err := s.Atomic(ctx, func(ctx context.Context) error { return s.AddToken(ctx, long, "owner", nil) }); err != nil {
		t.Fatal(err)
	}
	if got := must(s.Authenticate(ctx, long, 0))(t); got != nil {
		t.Fatal("a token longer than 8192 UTF-16 units authenticated")
	}
	if !must(s.TokenExists(ctx, "session-until-1000"))(t) {
		t.Fatal("an expired token is not recorded")
	}
	if err := s.RevokeToken(ctx, "session-without-end"); err != nil {
		t.Fatal(err)
	}
	if must(s.TokenExists(ctx, "session-without-end"))(t) || must(s.Authenticate(ctx, "session-without-end", 0))(t) != nil {
		t.Fatal("a revoked token remains")
	}
	// Recorded tokens are redacted.
	if got := must(s.Redact(ctx, "any", "Bearer session-until-1000"))(t); got != "Bearer [redacted]" {
		t.Fatalf("redacted = %q", got)
	}
}
