package store

import (
	"context"
	"errors"
	"math/rand/v2"
	"sync"
	"sync/atomic"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	// PageSize is the largest page a listing returns, and the page List reads.
	PageSize = 200
	// RevisionPageSize is the page of revisions a caller asks for when it has no other limit.
	RevisionPageSize = 100
	// InlineBodyBytes is the largest body stored in the row itself. A larger body goes to the canonical blobs
	// when the store has them; DSQL refuses a larger row, so a DSQL store without blobs refuses the write.
	InlineBodyBytes = 256 * 1024

	// A transaction that loses a serialization conflict is tried again after a wait drawn uniformly below
	// retryBase·2^(n−1) for its n-th loss, at most retryCap ("full jitter"), so writers that lost to each other
	// spread out instead of retrying in step; the waits of one transaction add up to less than 375 ms.
	transactionAttempts = 5
	retryBase           = 25 * time.Millisecond
	retryCap            = 400 * time.Millisecond
	blobMarker          = "milo:blob:"
	maxConnections      = 8
	connectTimeout      = 15 * time.Second
)

// Mode selects how the store reaches its database.
type Mode string

const (
	// ModePostgres connects with a PostgreSQL URL.
	ModePostgres Mode = "postgres"
	// ModeDSQL connects to an Aurora DSQL endpoint with IAM authentication tokens.
	ModeDSQL Mode = "dsql"
)

// Kind names a collection of entity documents (users, projects, runs, ...).
type Kind string

// Guard is a check a transaction makes before its writes; an error refuses the transaction.
type Guard func(ctx context.Context) error

// BodyBlob references a body kept in the canonical blobs instead of its row.
type BodyBlob struct {
	Key    string `json:"key"`
	SHA256 string `json:"sha256"`
	Bytes  int64  `json:"bytes"`
}

// CanonicalBlobs keeps bodies too large for a row.
type CanonicalBlobs interface {
	Write(ctx context.Context, body []byte) (BodyBlob, error)
	Read(ctx context.Context, reference BodyBlob) ([]byte, error)
}

// Options configure a Store. Pool, when given, is used as is (and closed with the store); otherwise the store
// connects with URL, or to Endpoint in ModeDSQL.
type Options struct {
	URL           string
	Mode          Mode
	Endpoint      string
	Region        string
	User          string
	EncryptionKey string
	Blobs         CanonicalBlobs
	Pool          *pgxpool.Pool
	// Credentials sign DSQL authentication tokens; the default AWS credential chain when nil.
	Credentials aws.CredentialsProvider
	// Records is the record contract the store keeps: every body it reads is returned as the contract knows
	// it, and it writes no body the contract refuses. Nil stores and returns bodies as given.
	Records Records
}

// Records is the canonical-record contract of an installation's release. Known is a stored body of a kind
// without the members the contract does not know (a field a later release added), and otherwise as stored;
// Check reports whether a body of a kind is valid under the contract, unknown members included.
type Records interface {
	Known(kind string, body []byte) []byte
	Check(kind string, body []byte) error
}

// Store is the shared durable state of one installation.
type Store struct {
	pool  *pgxpool.Pool
	mode  Mode
	blobs CanonicalBlobs
	codec *codec
	// records is the record contract the store reads and writes bodies through; nil for none.
	records Records
	// lane queues this instance's transactions: the database fence serializes them anyway, and queueing
	// before the snapshot keeps unrelated local writers from exhausting each other's retries.
	lane chan struct{}
	// jitter draws a wait in [0, n) for a retry; wait sleeps for it unless the context ends first.
	jitter func(n int64) int64
	wait   func(ctx context.Context, d time.Duration) error

	mu            sync.Mutex
	leaseGuard    Guard
	admissionOpen bool
}

type txState struct {
	tx     pgx.Tx
	epoch  int64
	active atomic.Bool
	// mu keeps one statement at a time on the transaction's connection.
	mu sync.Mutex

	auditMu       sync.Mutex
	auditLoaded   bool
	auditSequence int64
}

// txKey keys a store's own transaction in a context, so another store's transaction is never mistaken for it.
type txKey struct{ store *Store }

var errSerializationConflict = errors.New("store: installation fence moved")

type querier interface {
	Exec(ctx context.Context, sql string, arguments ...any) (pgconn.CommandTag, error)
	Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error)
}

func fail(code domain.Code) error { return domain.NewError(code) }

// New returns a store for the options. It does not connect; Open checks the database.
func New(ctx context.Context, options Options) (*Store, error) {
	c, err := newCodec(options.EncryptionKey)
	if err != nil {
		return nil, err
	}
	pool := options.Pool
	if pool == nil {
		ready := options.URL != ""
		if options.Mode == ModeDSQL {
			ready = options.Endpoint != ""
		}
		if !ready {
			return nil, fail(domain.NotReady)
		}
		var config *pgxpool.Config
		if options.Mode == ModeDSQL {
			config, err = dsqlConfig(ctx, options)
		} else {
			config, err = pgxpool.ParseConfig(options.URL)
		}
		if err != nil {
			return nil, err
		}
		config.MaxConns = maxConnections
		config.MinConns = 0
		config.ConnConfig.ConnectTimeout = connectTimeout
		if pool, err = pgxpool.NewWithConfig(ctx, config); err != nil {
			return nil, err
		}
	}
	return &Store{
		pool:          pool,
		mode:          options.Mode,
		blobs:         options.Blobs,
		codec:         c,
		records:       options.Records,
		lane:          make(chan struct{}, 1),
		jitter:        rand.Int64N,
		wait:          sleep,
		admissionOpen: true,
	}, nil
}

// SetLeaseGuard sets the check every guarded transaction makes before its writes and before it commits; nil
// removes it.
func (s *Store) SetLeaseGuard(guard Guard) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.leaseGuard = guard
}

// StopAdmission refuses AssertControl from now on.
func (s *Store) StopAdmission() {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.admissionOpen = false
}

// AssertControl checks that this store still admits work under its lease guard.
func (s *Store) AssertControl(ctx context.Context) error {
	s.mu.Lock()
	guard, open := s.leaseGuard, s.admissionOpen
	s.mu.Unlock()
	if !open || guard == nil {
		return fail(domain.NotReady)
	}
	return guard(ctx)
}

func (s *Store) guard() Guard {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.leaseGuard
}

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

// with runs use with the transaction in ctx, or with the pool outside one.
func (s *Store) with(ctx context.Context, use func(q querier) error) error {
	state, err := s.transactionOf(ctx)
	if err != nil {
		return err
	}
	if state == nil {
		return use(s.pool)
	}
	state.mu.Lock()
	defer state.mu.Unlock()
	if !state.active.Load() {
		return fail(domain.InternalError)
	}
	return use(state.tx)
}

func (s *Store) exec(ctx context.Context, sql string, arguments ...any) (pgconn.CommandTag, error) {
	var tag pgconn.CommandTag
	err := s.with(ctx, func(q querier) (err error) {
		tag, err = q.Exec(ctx, sql, arguments...)
		return err
	})
	return tag, err
}

// write runs a statement that changes state; it needs a transaction.
func (s *Store) write(ctx context.Context, sql string, arguments ...any) (pgconn.CommandTag, error) {
	if _, err := s.requireTransaction(ctx); err != nil {
		return pgconn.CommandTag{}, err
	}
	return s.exec(ctx, sql, arguments...)
}

// rows collects the rows of a query, scanning each with scan.
func (s *Store) rows(ctx context.Context, sql string, arguments []any, scan func(pgx.Rows) error) error {
	return s.with(ctx, func(q querier) error {
		rows, err := q.Query(ctx, sql, arguments...)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			if err := scan(rows); err != nil {
				return err
			}
		}
		return rows.Err()
	})
}

// Open checks that the database holds the canonical schema.
func (s *Store) Open(ctx context.Context) error {
	return s.rows(ctx, "SELECT epoch FROM installation_fence WHERE id=1", nil, func(pgx.Rows) error { return nil })
}

// Close closes the store's connections.
func (s *Store) Close() { s.pool.Close() }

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
	return s.transact(ctx, operation, guard)
}

func (s *Store) transact(ctx context.Context, operation func(ctx context.Context) error, guard bool) error {
	for attempt := 0; attempt < transactionAttempts; attempt++ {
		err := s.attempt(ctx, operation, guard)
		if err == nil {
			return nil
		}
		if !retryable(err) {
			return err
		}
		if attempt+1 == transactionAttempts {
			break
		}
		if err := s.wait(ctx, retryWait(attempt, s.jitter)); err != nil {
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

func (s *Store) attempt(ctx context.Context, operation func(ctx context.Context) error, guard bool) error {
	tx, err := s.pool.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.RepeatableRead})
	if err != nil {
		return err
	}
	state := &txState{tx: tx}
	state.active.Store(true)
	defer func() {
		state.mu.Lock()
		state.active.Store(false)
		state.mu.Unlock()
		// Rolling back a committed transaction does nothing; a failed rollback keeps the original failure.
		_ = tx.Rollback(context.WithoutCancel(ctx))
	}()
	inner := context.WithValue(ctx, txKey{s}, state)
	found := false
	if err := s.rows(inner, "SELECT epoch FROM installation_fence WHERE id=1", nil, func(rows pgx.Rows) error {
		found = true
		return rows.Scan(&state.epoch)
	}); err != nil {
		return err
	}
	if !found {
		return fail(domain.NotReady)
	}
	if guard {
		if err := s.check(inner); err != nil {
			return err
		}
		if err := CheckStep(inner); err != nil {
			return err
		}
	}
	admitted, err := s.exec(inner, "UPDATE installation_fence SET epoch=epoch+1 WHERE id=1 AND epoch=$1", state.epoch)
	if err != nil {
		return err
	}
	if admitted.RowsAffected() != 1 {
		return errSerializationConflict
	}
	if err := operation(inner); err != nil {
		return err
	}
	if guard {
		if err := s.check(inner); err != nil {
			return err
		}
	}
	state.mu.Lock()
	defer state.mu.Unlock()
	return tx.Commit(ctx)
}

func (s *Store) check(ctx context.Context) error {
	if guard := s.guard(); guard != nil {
		return guard(ctx)
	}
	return nil
}

func retryable(err error) bool {
	if errors.Is(err, errSerializationConflict) {
		return true
	}
	var pgErr *pgconn.PgError
	return errors.As(err, &pgErr) && (pgErr.Code == "40001" || pgErr.Code == "OC001")
}
