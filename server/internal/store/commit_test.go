package store

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/storetest"
	"github.com/haandol/milo/server/internal/store/table"
)

// interrupted is a DynamoDB client whose transactions pass through before: an error it returns replaces the
// request, as a process that stops or a connection that fails there leaves it. after sees each answered one.
type interrupted struct {
	Database
	mu     sync.Mutex
	before func(input *dynamodb.TransactWriteItemsInput) error
	after  func(input *dynamodb.TransactWriteItemsInput) error
}

func (c *interrupted) TransactWriteItems(ctx context.Context, input *dynamodb.TransactWriteItemsInput, options ...func(*dynamodb.Options)) (*dynamodb.TransactWriteItemsOutput, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.before != nil {
		if err := c.before(input); err != nil {
			return nil, err
		}
	}
	answer, err := c.Database.TransactWriteItems(ctx, input, options...)
	if err == nil && c.after != nil {
		err = c.after(input)
	}
	return answer, err
}

// decides reports whether a transaction is the one that decides a pending commit, and applies whether it applies
// part of one.
func decides(input *dynamodb.TransactWriteItemsInput) bool {
	return len(input.TransactItems) == 1 && input.TransactItems[0].Update != nil
}
func applies(input *dynamodb.TransactWriteItemsInput) bool {
	check := input.TransactItems[0].ConditionCheck
	return check != nil && strings.Contains(*check.ConditionExpression, "pending")
}

func (d *database) interrupted(client *interrupted) *Store {
	client.Database = d.Client
	return d.store(func(o *Options) { o.Client = client })
}

// fill creates count documents and an audit entry for each, count×3 writes, in one transaction.
func fill(ctx context.Context, s *Store, count int) error {
	return s.Atomic(ctx, func(ctx context.Context) error {
		for i := range count {
			if _, err := s.Put(ctx, "runs", document(fmt.Sprintf("run-%04d", i), "p"), 0); err != nil {
				return err
			}
			if err := s.Audit(ctx, "p", "actor", "created", fmt.Sprintf("run-%04d", i), 1); err != nil {
				return err
			}
		}
		return nil
	})
}

// leftovers are the items that belong to no record: a journal, or a pending commit in the fence.
func leftovers(d *database) []string {
	var left []string
	for _, item := range d.Items() {
		if key := item.Key(); strings.HasPrefix(key.Partition, "journal#") || key == table.FenceKey && item.Has(table.Pending) {
			left = append(left, key.Partition)
		}
	}
	return left
}

func TestCommitsMoreWritesThanOneDatabaseTransactionHolds(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	s := d.store()
	// 1,050 writes, many times what one DynamoDB transaction takes.
	if err := fill(ctx, s, 350); err != nil {
		t.Fatal(err)
	}
	state := d.State()
	if len(state.Documents) != 350 || len(state.Revisions) != 350 || len(state.Audit) != 350 || state.Audit[349].Sequence != 350 {
		t.Fatalf("documents %d, revisions %d, audit %d", len(state.Documents), len(state.Revisions), len(state.Audit))
	}
	if left := leftovers(d); len(left) != 0 {
		t.Fatalf("left behind: %v", left)
	}
	// Changing and removing in the same way, one membership among the documents.
	membership := json.RawMessage(`{"id":"m","projectId":"p","revision":0}`)
	must(put(ctx, s, "memberships", membership, 0))(t)
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for i := range 350 {
			if _, err := s.Put(ctx, "runs", document(fmt.Sprintf("run-%04d", i), "p"), 1); err != nil {
				return err
			}
		}
		return s.RemoveMembership(ctx, "m")
	}); err != nil {
		t.Fatal(err)
	}
	if got := must(s.Get(ctx, "memberships", "m"))(t); got != nil {
		t.Fatalf("membership = %s", got)
	}
	for _, value := range must(s.List(ctx, "runs", nil))(t) {
		if revisionOf(t, value) != 2 {
			t.Fatalf("run = %s", value)
		}
	}
}

func TestCommitsMoreBytesThanOneDatabaseTransactionHolds(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	s := d.store()
	// 24 documents of almost the largest inline body, each written with its revision: 12 MB in 48 writes.
	padding := strings.Repeat("한", InlineBodyBytes/3-100)
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for i := range 24 {
			value := json.RawMessage(fmt.Sprintf(`{"id":"run-%02d","projectId":"p","text":%q}`, i, padding))
			if _, err := s.Put(ctx, "runs", value, 0); err != nil {
				return err
			}
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if listed := must(s.List(ctx, "runs", nil))(t); len(listed) != 24 || fields(t, listed[23])["text"] != padding {
		t.Fatalf("listed %d", len(listed))
	}
	if left := leftovers(d); len(left) != 0 {
		t.Fatalf("left behind: %v", left)
	}
}

func TestTheNextTransactionFinishesADecidedCommit(t *testing.T) {
	t.Parallel()
	stopped := errors.New("the process stopped")
	for label, part := range map[string]int{"before any write is applied": 0, "between two parts": 2} {
		t.Run(label, func(t *testing.T) {
			t.Parallel()
			ctx := testContext(t)
			d := newDatabase(t)
			applied := 0
			s := d.interrupted(&interrupted{before: func(input *dynamodb.TransactWriteItemsInput) error {
				if !applies(input) {
					return nil
				}
				if applied++; applied > part {
					return stopped
				}
				return nil
			}})
			// The commit was decided, so its transaction succeeded.
			if err := fill(ctx, s, 150); err != nil {
				t.Fatal(err)
			}
			if count := len(d.State().Documents); count == 150 {
				t.Fatal("the commit was applied whole: nothing was interrupted")
			}
			// Another process's transactions at once: each sees all of it, whoever finishes it.
			var group sync.WaitGroup
			for i := range 3 {
				other := d.store()
				group.Go(func() {
					err := other.Atomic(ctx, func(ctx context.Context) error {
						runs, err := other.List(ctx, "runs", nil)
						if err == nil && len(runs) != 150 {
							err = fmt.Errorf("a transaction saw %d of 150 documents", len(runs))
						}
						if err != nil {
							return err
						}
						_, err = other.Put(ctx, "notes", document(fmt.Sprintf("note-%d", i), "p"), 0)
						return err
					})
					if err != nil {
						t.Error(err)
					}
				})
			}
			group.Wait()
			state := d.State()
			if len(state.Documents) != 153 || len(state.Audit) != 150 || len(leftovers(d)) != 0 {
				t.Fatalf("documents %d, audit %d, left %v", len(state.Documents), len(state.Audit), leftovers(d))
			}
		})
	}
}

func TestACommitStoppedBeforeItsDecisionIsNeverRead(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	stopped := errors.New("the process stopped")
	s := d.interrupted(&interrupted{before: func(input *dynamodb.TransactWriteItemsInput) error {
		if decides(input) {
			return stopped
		}
		return nil
	}})
	if err := fill(ctx, s, 150); !errors.Is(err, stopped) {
		t.Fatalf("Atomic = %v", err)
	}
	other := d.store()
	must(put(ctx, other, "notes", document("note", "p"), 0))(t)
	if state := d.State(); len(state.Documents) != 1 || len(state.Audit) != 0 {
		t.Fatalf("documents %d, audit %d", len(state.Documents), len(state.Audit))
	}
}

func TestALargeCommitLosesToAnotherWriterWhole(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	other := d.store()
	lost := false
	s := d.interrupted(&interrupted{before: func(input *dynamodb.TransactWriteItemsInput) error {
		if decides(input) && !lost {
			lost = true
			_, err := put(ctx, other, "runs", document("run-0000", "p"), 0)
			return err
		}
		return nil
	}})
	// Its journal was complete when the other writer took one of its documents: run again, it finds the document.
	wantCode(t, fill(ctx, s, 150), domain.Conflict)
	if state := d.State(); len(state.Documents) != 1 || len(state.Audit) != 0 || len(leftovers(d)) != 0 {
		t.Fatalf("documents %d, audit %d, left %v", len(state.Documents), len(state.Audit), leftovers(d))
	}
}

func TestWritersOfDifferentRecordsSerialize(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	first, second := d.store(), d.store()
	// Each may create its record only while the other's does not exist. They read before either writes.
	var read sync.WaitGroup
	read.Add(2)
	claim := func(s *Store, mine, others string) error {
		ran := false
		return s.Atomic(ctx, func(ctx context.Context) error {
			taken, err := s.Get(ctx, "runs", others)
			if !ran {
				ran = true
				read.Done()
				read.Wait()
			}
			if err != nil {
				return err
			}
			if taken != nil {
				return domain.NewError(domain.Forbidden)
			}
			_, err = s.Put(ctx, "runs", document(mine, "p"), 0)
			return err
		})
	}
	failures := make(chan error, 2)
	go func() { failures <- claim(first, "a", "b") }()
	go func() { failures <- claim(second, "b", "a") }()
	one, two := <-failures, <-failures
	if (one == nil) == (two == nil) {
		t.Fatalf("claims = %v, %v, want one refused", one, two)
	}
	if documents := d.State().Documents; len(documents) != 1 {
		t.Fatalf("documents = %+v", documents)
	}
}

func TestAConclusionFromATornReadIsNotKept(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	s, other := d.store(), d.store()
	pair := func(s *Store, revision int64) error {
		return s.Atomic(ctx, func(ctx context.Context) error {
			for _, id := range []string{"left", "right"} {
				if _, err := s.Put(ctx, "runs", document(id, "p"), revision); err != nil {
					return err
				}
			}
			return nil
		})
	}
	if err := pair(s, 0); err != nil {
		t.Fatal(err)
	}
	for _, writes := range []bool{true, false} {
		moved := false
		torn := errors.New("the two halves disagree")
		attempts := 0
		err := s.Atomic(ctx, func(ctx context.Context) error {
			attempts++
			left, err := s.Require(ctx, "runs", "left")
			if err != nil {
				return err
			}
			if !moved {
				moved = true
				if err := pair(other, revisionOf(t, left)); err != nil {
					return err
				}
			}
			right, err := s.Require(ctx, "runs", "right")
			if err != nil {
				return err
			}
			if revisionOf(t, left) != revisionOf(t, right) {
				if writes {
					_, err = s.Put(ctx, "notes", document("torn", "p"), 0)
					return err
				}
				return torn
			}
			return nil
		})
		if err != nil || attempts != 2 {
			t.Fatalf("Atomic = %v after %d attempts", err, attempts)
		}
	}
	if note := must(s.Get(ctx, "notes", "torn"))(t); note != nil {
		t.Fatal("a write from a torn read was kept")
	}
}

func TestATransactionReadsItsOwnWrites(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	if err := fill(ctx, s, 5); err != nil {
		t.Fatal(err)
	}
	project := "p"
	if err := s.Atomic(ctx, func(ctx context.Context) error {
		for _, id := range []string{"run-0002a", "run-0000"} {
			if _, err := s.Put(ctx, "runs", document(id, "p"), map[string]int64{"run-0000": 1}[id]); err != nil {
				return err
			}
		}
		if _, err := s.Put(ctx, "runs", document("run-0002a", "p"), 1); err != nil {
			return err
		}
		if _, err := s.Put(ctx, "runs", document("run-0003", "other"), 0); err == nil {
			t.Error("an id of another project's document was taken")
		}
		if err := s.Audit(ctx, "p", "actor", "changed", "run-0000", 2); err != nil {
			return err
		}
		if got := strings.Join(ids(t, must(s.Page(ctx, "runs", &project, "run-0001", 3))(t)), ","); got != "run-0002,run-0002a,run-0003" {
			t.Errorf("page = %s", got)
		}
		if got := len(must(s.List(ctx, "runs", nil))(t)); got != 6 {
			t.Errorf("list = %d", got)
		}
		if got := must(s.Revisions(ctx, "runs", "run-0002a", "p", 0, 10))(t); len(got) != 2 || revisionOf(t, got[1]) != 2 {
			t.Errorf("revisions = %s", got)
		}
		if recent := must(s.RecentHistory(ctx, "p", 2))(t); recent[0].Action != "changed" || recent[0].Sequence != 6 || recent[1].Sequence != 5 {
			t.Errorf("recent = %+v", recent)
		}
		if found := must(s.GetMany(ctx, "runs", []string{"run-0000", "run-0002a", "none"}))(t); len(found) != 2 || revisionOf(t, found["run-0000"]) != 2 {
			t.Errorf("found = %s", found)
		}
		return s.SaveSecret(ctx, "p", "credential", Credential{Token: "a-long-enough-token"})
	}); err != nil {
		t.Fatal(err)
	}
	// Outside the transaction nobody saw them before its end; now everybody does.
	if got := must(s.Get(ctx, "runs", "run-0002a"))(t); revisionOf(t, got) != 2 {
		t.Fatalf("run = %s", got)
	}
}

func TestDocumentsOfProjectsWithSimilarNamesStayApart(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	s := newDatabase(t).store()
	for id, project := range map[string]string{"a": "p", "b": "p#x", "c": "p-2", "x#d": "p"} {
		must(put(ctx, s, "runs", document(id, project), 0))(t)
	}
	for project, want := range map[string]string{"p": "a,x#d", "p#x": "b", "p-2": "c", "": ""} {
		if got := strings.Join(ids(t, must(s.List(ctx, "runs", &project))(t)), ","); got != want {
			t.Errorf("list of %q = %s, want %s", project, got, want)
		}
	}
	if got := strings.Join(ids(t, must(s.List(ctx, "runs", nil))(t)), ","); got != "a,b,c,x#d" {
		t.Errorf("list = %s", got)
	}
	// A key DynamoDB cannot hold is refused before anything is written.
	_, err := put(ctx, s, "runs", document(strings.Repeat("i", 2000), "p"), 0)
	wantCode(t, err, domain.InvalidInput)
	if got := must(s.Get(ctx, "runs", strings.Repeat("i", 5000)))(t); got != nil {
		t.Fatalf("got %s", got)
	}
}

func TestACredentialAndASessionAreRecordedOnce(t *testing.T) {
	t.Parallel()
	ctx := testContext(t)
	d := newDatabase(t)
	s := d.store()
	save := func(project, token string) error {
		return s.Atomic(ctx, func(ctx context.Context) error {
			if err := s.SaveSecret(ctx, project, "credential", Credential{Token: token}); err != nil {
				return err
			}
			return s.AddToken(ctx, "session-"+token, "owner", nil)
		})
	}
	if err := save("one", "first-token"); err != nil {
		t.Fatal(err)
	}
	before := d.Everything()
	wantCode(t, save("two", "second-token"), domain.Conflict)
	wantCode(t, s.Atomic(ctx, func(ctx context.Context) error { return s.AddToken(ctx, "session-first-token", "other", nil) }), domain.Conflict)
	if d.Everything() != before {
		t.Fatalf("state = %s, want %s", d.Everything(), before)
	}
	if len(storetest.Of(d.State().Documents, "users")) != 0 {
		t.Fatal("a document was written")
	}
}
