package store

import (
	"context"
	"errors"
	"sync"
	"sync/atomic"
	"time"

	"github.com/aws/aws-sdk-go-v2/service/dynamodb/types"

	"github.com/haandol/milo/server/internal/domain"
)

// txState is one attempt of a transaction: the writes it will commit.
type txState struct {
	active atomic.Bool

	mu     sync.Mutex
	writes []write
	index  map[key]int
	// latest is the last revision of each document the transaction read or wrote, by partition.
	latest map[string]item
	// sequence is the audit sequence the transaction reached.
	sequence int64
}

// txKey keys a store's own transaction in a context, so another store's transaction is never mistaken for it.
type txKey struct{ store *Store }

// errFenceMoved is a transaction that lost to another writer.
var errFenceMoved = errors.New("store: installation fence moved")

// transactionOf returns the store's transaction in ctx, nil when there is none, and an internal error when ctx
// carries one that already ended.
func (s *Store) transactionOf(ctx context.Context) (*txState, error) {
	state, _ := ctx.Value(txKey{s}).(*txState)
	if state != nil && !state.active.Load() {
		return nil, fail(domain.InternalError)
	}
	return state, nil
}

func (s *Store) requireTransaction(ctx context.Context) (*txState, error) {
	state, err := s.transactionOf(ctx)
	if err == nil && state == nil {
		err = fail(domain.InternalError)
	}
	return state, err
}

// Atomic runs operation in one canonical transaction under the lease and step guards. Inside a transaction of
// this store it joins that transaction. The operation must keep external I/O out: it may run more than once.
// One that loses every attempt to other writers fails with domain.WriteContention, a conflict that says nothing
// about the operation.
func (s *Store) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	return s.transaction(ctx, operation, true)
}

func (s *Store) transaction(ctx context.Context, operation func(ctx context.Context) error, guard bool) error {
	parent, err := s.transactionOf(ctx)
	if err != nil {
		return err
	}
	if parent != nil {
		return operation(ctx)
	}
	select {
	case s.lane <- struct{}{}:
	case <-ctx.Done():
		return ctx.Err()
	}
	defer func() { <-s.lane }()
	for attempt := 0; attempt < transactionAttempts; attempt++ {
		if attempt > 0 {
			if err := s.wait(ctx, retryWait(attempt-1, s.jitter)); err != nil {
				return err
			}
		}
		if err := s.attempt(ctx, operation, guard); !lostToAnother(err) {
			return err
		}
	}
	return &domain.WriteContention{}
}

// retryWait is the wait before the attempt after the (attempt+1)-th lost conflict: a draw of jitter below the
// capped exponential bound.
func retryWait(attempt int, jitter func(n int64) int64) time.Duration {
	bound := retryCap
	if attempt < 8 {
		bound = min(retryBase<<attempt, retryCap)
	}
	return time.Duration(jitter(int64(bound)))
}

// sleep waits for d, or returns the context's error once it ends first.
func sleep(ctx context.Context, d time.Duration) error {
	if d <= 0 {
		return ctx.Err()
	}
	timer := time.NewTimer(d)
	defer timer.Stop()
	select {
	case <-timer.C:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// attempt runs the operation once on the current epoch and commits its writes if the epoch has not moved. The
// operation's reads are not one snapshot: each shows the records at its own time. So whatever it concluded, an
// error included, counts only when the epoch is still the one it began on.
func (s *Store) attempt(ctx context.Context, operation func(ctx context.Context) error, guard bool) error {
	current, err := s.settledFence(ctx)
	if err != nil {
		return err
	}
	state := &txState{index: map[key]int{}, latest: map[string]item{}, sequence: current.sequence}
	state.active.Store(true)
	defer func() {
		state.mu.Lock()
		state.active.Store(false)
		state.mu.Unlock()
	}()
	if err := s.run(context.WithValue(ctx, txKey{s}, state), operation, guard); err != nil {
		if moved, readErr := s.moved(ctx, current); readErr == nil && moved {
			return errFenceMoved
		}
		return err
	}
	state.mu.Lock()
	defer state.mu.Unlock()
	state.active.Store(false)
	if len(state.writes) == 0 {
		moved, err := s.moved(ctx, current)
		if err == nil && moved {
			err = errFenceMoved
		}
		return err
	}
	return s.commit(ctx, current, state.writes, state.sequence)
}

func (s *Store) run(ctx context.Context, operation func(ctx context.Context) error, guard bool) error {
	if guard {
		if err := s.check(ctx); err != nil {
			return err
		}
		if err := CheckStep(ctx); err != nil {
			return err
		}
	}
	if err := operation(ctx); err != nil {
		return err
	}
	if guard {
		return s.check(ctx)
	}
	return nil
}

func (s *Store) check(ctx context.Context) error {
	if guard := s.guard(); guard != nil {
		return guard(ctx)
	}
	return nil
}

// lostToAnother reports whether a transaction failed because of another writer's, so running it again on the
// state that one left may succeed.
func lostToAnother(err error) bool {
	if errors.Is(err, errFenceMoved) {
		return true
	}
	var conflict *types.TransactionConflictException
	return errors.As(err, &conflict) || canceledFor(err, "TransactionConflict", "ThrottlingError", "ProvisionedThroughputExceeded")
}

// canceledFor reports whether DynamoDB canceled a transaction for one of the reasons.
func canceledFor(err error, reasons ...string) bool {
	var canceled *types.TransactionCanceledException
	if !errors.As(err, &canceled) {
		return false
	}
	for _, reason := range canceled.CancellationReasons {
		for _, wanted := range reasons {
			if reason.Code != nil && *reason.Code == wanted {
				return true
			}
		}
	}
	return false
}
