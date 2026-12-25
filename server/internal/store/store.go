package store

import (
	"context"
	"math/rand/v2"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/dynamodb"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/store/table"
)

const (
	// PageSize is the largest page a listing returns.
	PageSize = 200
	// RevisionPageSize is the page of revisions a caller asks for when it has no other limit.
	RevisionPageSize = 100
	// InlineBodyBytes is the largest body stored in the item itself, below DynamoDB's 400 KB for an item. A larger
	// body goes to the canonical blobs; a store without blobs refuses the write.
	InlineBodyBytes = 256 * 1024

	// A transaction that loses to another writer is tried again after a wait drawn uniformly below
	// retryBase·2^(n−1) for its n-th loss, at most retryCap ("full jitter"), so writers that lost to each other
	// spread out instead of retrying in step; the waits of one transaction add up to less than 375 ms.
	transactionAttempts = 5
	retryBase           = 25 * time.Millisecond
	retryCap            = 400 * time.Millisecond
	blobMarker          = "milo:blob:"
	// parallelReads bounds the reads one GetMany has under way.
	parallelReads = 8
)

// Kind names a collection of entity documents (users, projects, runs, ...).
type Kind string

// Guard is a check a transaction makes before its writes; an error refuses the transaction.
type Guard func(ctx context.Context) error

// BodyBlob references a body kept in the canonical blobs instead of its item.
type BodyBlob struct {
	Key    string `json:"key"`
	SHA256 string `json:"sha256"`
	Bytes  int64  `json:"bytes"`
}

// CanonicalBlobs keeps bodies too large for an item.
type CanonicalBlobs interface {
	Write(ctx context.Context, body []byte) (BodyBlob, error)
	Read(ctx context.Context, reference BodyBlob) ([]byte, error)
}

// Database is the part of the DynamoDB client the store uses.
type Database interface {
	GetItem(ctx context.Context, input *dynamodb.GetItemInput, options ...func(*dynamodb.Options)) (*dynamodb.GetItemOutput, error)
	Query(ctx context.Context, input *dynamodb.QueryInput, options ...func(*dynamodb.Options)) (*dynamodb.QueryOutput, error)
	UpdateItem(ctx context.Context, input *dynamodb.UpdateItemInput, options ...func(*dynamodb.Options)) (*dynamodb.UpdateItemOutput, error)
	TransactWriteItems(ctx context.Context, input *dynamodb.TransactWriteItemsInput, options ...func(*dynamodb.Options)) (*dynamodb.TransactWriteItemsOutput, error)
}

var _ Database = (*dynamodb.Client)(nil)

// Options configure a Store.
type Options struct {
	// Table is the canonical table's name.
	Table string
	// Client reaches the table's DynamoDB.
	Client        Database
	EncryptionKey string
	Blobs         CanonicalBlobs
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
	client Database
	table  *string
	blobs  CanonicalBlobs
	codec  *codec
	// records is the record contract the store reads and writes bodies through; nil for none.
	records Records
	// lane queues this instance's transactions: the installation's epoch serializes them anyway, and queueing
	// before the epoch is read keeps unrelated local writers from exhausting each other's retries.
	lane chan struct{}
	// jitter draws a wait in [0, n) for a retry; wait sleeps for it unless the context ends first.
	jitter func(n int64) int64
	wait   func(ctx context.Context, d time.Duration) error

	mu            sync.Mutex
	leaseGuard    Guard
	admissionOpen bool
}

// item and key are the table's.
type (
	item = table.Item
	key  = table.Key
)

func fail(code domain.Code) error { return domain.NewError(code) }

// New returns a store for the options. It does not connect; Open checks the table.
func New(options Options) (*Store, error) {
	c, err := newCodec(options.EncryptionKey)
	if err != nil {
		return nil, err
	}
	if options.Table == "" || options.Client == nil {
		return nil, fail(domain.NotReady)
	}
	return &Store{
		client:        options.Client,
		table:         aws.String(options.Table),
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

// Open checks that the canonical table can be read.
func (s *Store) Open(ctx context.Context) error {
	_, err := s.readFence(ctx)
	return err
}

// Close ends the store's use. Its client holds nothing that has to be closed.
func (s *Store) Close() {}
