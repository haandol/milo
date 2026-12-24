// Package storage keeps the API's objects outside the canonical store's rows: the canonical bodies too large for
// a row and each runtime job's input and output, in one versioned S3 bucket.
package storage

import (
	"bytes"
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"io"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	v4 "github.com/aws/aws-sdk-go-v2/aws/signer/v4"
	"github.com/aws/aws-sdk-go-v2/service/s3"
	s3types "github.com/aws/aws-sdk-go-v2/service/s3/types"
	"github.com/aws/smithy-go"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/store"
)

const (
	// objectTimeout bounds one object read (both of its attempts) or write.
	objectTimeout = 30 * time.Second
	// GrantLifetime is how long a job's input and output grants hold.
	GrantLifetime = 9 * time.Hour
	// MaxCanonicalBytes is the largest canonical body the bucket keeps.
	MaxCanonicalBytes = 64 * 1024 * 1024
	// RuntimeInputMaxBytes is the runtime contract's largest job input.
	RuntimeInputMaxBytes = 64 * 1024 * 1024
	// RuntimeOutputMaxBytes is the runtime contract's largest job output, which the output grant bounds.
	RuntimeOutputMaxBytes = 64 * 1024 * 1024
)

var (
	bucketName   = regexp.MustCompile(`^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$`)
	canonicalKey = regexp.MustCompile(`^canonical/[a-f0-9]{64}\.json$`)
	resultKey    = regexp.MustCompile(`^jobs/[A-Za-z0-9_-]+/output\.json$`)
)

func fail(code domain.Code) error { return domain.NewError(code) }

func digest(body []byte) string {
	sum := sha256.Sum256(body)
	return hex.EncodeToString(sum[:])
}

// Options say where the bucket is reached.
type Options struct {
	// Endpoint is the S3-compatible endpoint the API reaches the bucket at, such as the development object
	// store; empty is AWS S3 in the configuration's Region.
	Endpoint string
	// GrantEndpoint is where the runtime reaches the bucket when that differs from Endpoint; grants are signed
	// for it. Empty signs grants for Endpoint.
	GrantEndpoint string
	// PathStyle names the bucket in the path instead of the host, as an S3-compatible endpoint needs.
	PathStyle bool
	// Now is the clock that dates input grants, in milliseconds since the epoch; the system clock when nil.
	Now func() int64
}

// Artifacts is the bucket. Canonical data never becomes a grant: a grant names only one job's input object at
// one version, or that job's output key. Each call makes a single attempt; a read interrupted by a lost
// connection is read once more within the same time bound, and a conditional write is never sent again.
type Artifacts struct {
	bucket   string
	endpoint string
	client   *s3.Client
	grants   *s3.PresignClient
	now      func() int64
	// postClock dates output grants in tests; nil uses the SDK's signing time, which includes its clock skew.
	postClock func() time.Time
}

var _ store.CanonicalBlobs = (*Artifacts)(nil)

// New returns the bucket's artifacts, reached with cfg's credentials and Region. A bucket name S3 does not
// accept is not_ready.
func New(bucket string, cfg aws.Config, options Options) (*Artifacts, error) {
	if !bucketName.MatchString(bucket) {
		return nil, fail(domain.NotReady)
	}
	cfg = awssdk.With(cfg)
	client := func(endpoint string) *s3.Client {
		return s3.NewFromConfig(cfg, func(o *s3.Options) {
			o.RetryMaxAttempts = 1
			o.UsePathStyle = options.PathStyle
			if endpoint != "" {
				o.BaseEndpoint = aws.String(endpoint)
			}
		})
	}
	a := &Artifacts{bucket: bucket, endpoint: options.Endpoint, client: client(options.Endpoint), now: options.Now}
	grantClient := a.client
	if options.GrantEndpoint != "" {
		grantClient = client(options.GrantEndpoint)
	}
	a.grants = s3.NewPresignClient(grantClient)
	if a.now == nil {
		a.now = func() int64 { return time.Now().UnixMilli() }
	}
	return a, nil
}

// Bucket is the bucket's name.
func (a *Artifacts) Bucket() string { return a.bucket }

type object struct {
	body    []byte
	version string
}

// interruptedRead is a read that a lost connection or a transport timeout ended, which is read once more.
func interruptedRead(err error) bool {
	var timeout net.Error
	return errors.Is(err, syscall.ECONNRESET) || (errors.As(err, &timeout) && timeout.Timeout())
}

// object reads key (at version, the latest when empty), at most maximum bytes.
func (a *Artifacts) object(ctx context.Context, key string, maximum int64, version string) (object, error) {
	ctx, cancel := context.WithTimeout(ctx, objectTimeout)
	defer cancel()
	for attempt := 0; ; attempt++ {
		read, err := a.readObject(ctx, key, maximum, version)
		if err == nil || attempt >= 1 || ctx.Err() != nil || !interruptedRead(err) {
			return read, err
		}
	}
}

func (a *Artifacts) readObject(ctx context.Context, key string, maximum int64, version string) (object, error) {
	input := &s3.GetObjectInput{Bucket: aws.String(a.bucket), Key: aws.String(key)}
	if version != "" {
		input.VersionId = aws.String(version)
	}
	answer, err := a.client.GetObject(ctx, input)
	if err != nil {
		return object{}, err
	}
	if answer.Body == nil {
		return object{}, fail(domain.ProviderUnavailable)
	}
	defer answer.Body.Close()
	if answer.ContentLength != nil && *answer.ContentLength > maximum {
		return object{}, fail(domain.ProviderUnavailable)
	}
	body, err := io.ReadAll(io.LimitReader(answer.Body, maximum+1))
	if err != nil {
		return object{}, err
	}
	if int64(len(body)) > maximum {
		return object{}, fail(domain.ProviderUnavailable)
	}
	return object{body: body, version: aws.ToString(answer.VersionId)}, nil
}

// uncertainWrite is a conditional write whose outcome the answer does not settle: the object already exists,
// a concurrent conditional write, or the answer was lost.
func uncertainWrite(err error) bool {
	var api smithy.APIError
	if errors.As(err, &api) && slices.Contains([]string{"PreconditionFailed", "ConditionalRequestConflict", "RequestTimeout"}, api.ErrorCode()) {
		return true
	}
	return errors.Is(err, context.DeadlineExceeded) || errors.Is(err, context.Canceled) || interruptedRead(err)
}

// immutable writes body at key unless an object is already there, and answers the version that holds body.
// A write whose outcome is uncertain is never sent again: the exact bytes a read finds there settle it, and
// different bytes are a conflict.
func (a *Artifacts) immutable(ctx context.Context, key string, body []byte) (string, error) {
	sum := sha256.Sum256(body)
	write, cancel := context.WithTimeout(ctx, objectTimeout)
	answer, err := a.client.PutObject(write, &s3.PutObjectInput{
		Bucket:         aws.String(a.bucket),
		Key:            aws.String(key),
		Body:           bytes.NewReader(body),
		ContentType:    aws.String("application/json"),
		IfNoneMatch:    aws.String("*"),
		ChecksumSHA256: aws.String(base64.StdEncoding.EncodeToString(sum[:])),
	})
	cancel()
	if err == nil {
		return aws.ToString(answer.VersionId), nil
	}
	if !uncertainWrite(err) {
		return "", err
	}
	existing, readErr := a.object(ctx, key, MaxCanonicalBytes, "")
	if readErr != nil {
		return "", err
	}
	if !bytes.Equal(existing.body, body) {
		return "", fail(domain.Conflict)
	}
	return existing.version, nil
}

// Write keeps a canonical body under its digest (not_ready above MaxCanonicalBytes). Writing the same body
// again answers the same reference.
func (a *Artifacts) Write(ctx context.Context, body []byte) (store.BodyBlob, error) {
	if len(body) > MaxCanonicalBytes {
		return store.BodyBlob{}, fail(domain.NotReady)
	}
	sum := digest(body)
	key := "canonical/" + sum + ".json"
	if _, err := a.immutable(ctx, key, body); err != nil {
		return store.BodyBlob{}, err
	}
	return store.BodyBlob{Key: key, SHA256: sum, Bytes: int64(len(body))}, nil
}

// Read reads a canonical body and verifies its size and digest; a reference to anything else, or bytes that do
// not match it, is not_ready.
func (a *Artifacts) Read(ctx context.Context, reference store.BodyBlob) ([]byte, error) {
	if !canonicalKey.MatchString(reference.Key) || reference.Bytes > MaxCanonicalBytes {
		return nil, fail(domain.NotReady)
	}
	read, err := a.object(ctx, reference.Key, reference.Bytes, "")
	if err != nil {
		return nil, err
	}
	if int64(len(read.body)) != reference.Bytes || digest(read.body) != reference.SHA256 {
		return nil, fail(domain.NotReady)
	}
	return read.body, nil
}

// Prepared is a job's stored input and the grants a runtime start carries for it.
type Prepared struct {
	Input        runtime.RuntimeStartInput
	Output       runtime.RuntimeStartOutput
	InputKey     string
	OutputKey    string
	InputVersion string
}

// Prepare stores a job's input (its JSON text, at most RuntimeInputMaxBytes) once at the job's input key and
// grants the runtime a presigned GET of exactly that version and a presigned POST of the job's output key: a
// JSON body of 1 to RuntimeOutputMaxBytes bytes. Both grants hold for GrantLifetime. The input grant is dated
// by the clock and expires GrantLifetime after its signing second; the output grant is dated when it is
// signed, which can be later, so its expiry is the one its signed policy states. Preparing the same job with
// other input is a conflict; a store that keeps no versions is not_ready.
func (a *Artifacts) Prepare(ctx context.Context, workID string, input []byte) (*Prepared, error) {
	if len(input) > RuntimeInputMaxBytes {
		return nil, fail(domain.NotReady)
	}
	inputKey, err := objects.Key(workID, objects.InputObject)
	if err != nil {
		return nil, err
	}
	outputKey, err := objects.Key(workID, objects.OutputObject)
	if err != nil {
		return nil, err
	}
	version, err := a.immutable(ctx, inputKey, input)
	if err != nil {
		return nil, err
	}
	if version == "" || version == "null" {
		return nil, fail(domain.NotReady)
	}
	signing := time.UnixMilli(a.now())
	get, err := a.grants.PresignGetObject(ctx, &s3.GetObjectInput{
		Bucket: aws.String(a.bucket), Key: aws.String(inputKey), VersionId: aws.String(version),
	}, func(o *s3.PresignOptions) {
		o.Expires = GrantLifetime
		o.Presigner = datedPresigner{signer: v4.NewSigner(), at: signing}
	})
	if err != nil {
		return nil, err
	}
	post := &postPolicy{clock: a.postClock}
	signed, err := a.grants.PresignPostObject(ctx, &s3.PutObjectInput{Bucket: aws.String(a.bucket), Key: aws.String(outputKey)},
		func(o *s3.PresignPostOptions) {
			o.Expires = GrantLifetime
			o.PostPresigner = post
		})
	if err != nil {
		return nil, err
	}
	fields, expiration := post.result()
	outputExpiresAt := js.DateParse(expiration)
	if outputExpiresAt != outputExpiresAt || outputExpiresAt <= float64(a.now()) {
		return nil, fail(domain.NotReady)
	}
	target := signed.URL
	if parsed, err := url.Parse(target); err == nil && parsed.Path == "" && parsed.RawQuery == "" {
		target += "/"
	}
	return &Prepared{
		Input: runtime.RuntimeStartInput{
			URL:       get.URL,
			Sha256:    digest(input),
			Bytes:     int64(len(input)),
			ExpiresAt: signing.Unix()*1000 + GrantLifetime.Milliseconds(),
		},
		Output: runtime.RuntimeStartOutput{
			URL:       target,
			Fields:    fields,
			ExpiresAt: int64(outputExpiresAt),
			MaxBytes:  RuntimeOutputMaxBytes,
		},
		InputKey:     inputKey,
		OutputKey:    outputKey,
		InputVersion: version,
	}, nil
}

// datedPresigner signs an input grant at a fixed time, with the response checksum mode and the unsigned payload
// in its signed query, which it lists in sorted order.
type datedPresigner struct {
	signer *v4.Signer
	at     time.Time
}

func (p datedPresigner) PresignHTTP(ctx context.Context, credentials aws.Credentials, r *http.Request, payloadHash, service, region string,
	_ time.Time, optFns ...func(*v4.SignerOptions)) (string, http.Header, error) {
	query := r.URL.Query()
	query.Set("x-amz-checksum-mode", "ENABLED")
	query.Set("X-Amz-Content-Sha256", payloadHash)
	r.URL.RawQuery = query.Encode()
	signed, header, err := p.signer.PresignHTTP(ctx, credentials, r, payloadHash, service, region, p.at, optFns...)
	if err != nil {
		return "", nil, err
	}
	u, err := url.Parse(signed)
	if err != nil {
		return "", nil, err
	}
	pairs := strings.Split(u.RawQuery, "&")
	name := func(pair string) string { key, _, _ := strings.Cut(pair, "="); return key }
	slices.SortStableFunc(pairs, func(a, b string) int { return strings.Compare(name(a), name(b)) })
	u.RawQuery = strings.Join(pairs, "&")
	return u.String(), header, nil
}

// postPolicy signs an output grant: a POST policy whose conditions bound the length and fix the content type,
// then every form field, the bucket and the key; it records the fields in the order the form sends them.
type postPolicy struct {
	clock      func() time.Time
	mu         sync.Mutex
	fields     runtime.Record[string]
	expiration string
}

var _ s3.PresignPost = (*postPolicy)(nil)

func (p *postPolicy) result() (runtime.Record[string], string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.fields, p.expiration
}

func hmacSHA256(key []byte, data string) []byte {
	mac := hmac.New(sha256.New, key)
	mac.Write([]byte(data))
	return mac.Sum(nil)
}

func (p *postPolicy) PresignPost(credentials aws.Credentials, bucket, key, region, service string, signingTime time.Time, _ []any,
	expirationTime time.Time, _ ...func(*v4.SignerOptions)) (map[string]string, error) {
	if p.clock != nil {
		signingTime = p.clock()
		expirationTime = signingTime.Add(GrantLifetime)
	}
	date := signingTime.UTC().Format("20060102T150405Z")
	scope := date[:8] + "/" + region + "/" + service + "/aws4_request"
	fields := runtime.Record[string]{
		{Key: "Content-Type", Value: "application/json"},
		{Key: "bucket", Value: bucket},
		{Key: "X-Amz-Algorithm", Value: "AWS4-HMAC-SHA256"},
		{Key: "X-Amz-Credential", Value: credentials.AccessKeyID + "/" + scope},
		{Key: "X-Amz-Date", Value: date},
	}
	if credentials.SessionToken != "" {
		fields = append(fields, runtime.Entry[string]{Key: "X-Amz-Security-Token", Value: credentials.SessionToken})
	}
	conditions := []any{
		[]any{"content-length-range", 1, RuntimeOutputMaxBytes},
		[]any{"eq", "$Content-Type", "application/json"},
	}
	for _, field := range fields {
		conditions = append(conditions, jsjson.Obj(field.Key, field.Value))
	}
	conditions = append(conditions, jsjson.Obj("key", key))
	expiration := expirationTime.UTC().Format("2006-01-02T15:04:05Z")
	document, err := jsjson.Stringify(jsjson.Obj("expiration", expiration, "conditions", conditions))
	if err != nil {
		return nil, err
	}
	policy := base64.StdEncoding.EncodeToString(document)
	signingKey := hmacSHA256([]byte("AWS4"+credentials.SecretAccessKey), date[:8])
	for _, part := range []string{region, service, "aws4_request"} {
		signingKey = hmacSHA256(signingKey, part)
	}
	signature := hex.EncodeToString(hmacSHA256(signingKey, policy))
	fields = append(fields,
		runtime.Entry[string]{Key: "key", Value: key},
		runtime.Entry[string]{Key: "Policy", Value: policy},
		runtime.Entry[string]{Key: "X-Amz-Signature", Value: signature})
	values := map[string]string{}
	for _, field := range fields {
		values[field.Key] = field.Value
	}
	p.mu.Lock()
	p.fields, p.expiration = fields, expiration
	p.mu.Unlock()
	return values, nil
}

// errorCode is the S3 error code of err, empty when it is not an S3 answer.
func errorCode(err error) string {
	var api smithy.APIError
	if errors.As(err, &api) {
		return api.ErrorCode()
	}
	return ""
}

// Result reads a job's output (key must be a job output key, invalid_input otherwise): nil when there is none.
// A denied read is told apart by listing exactly that key: nil when the listing shows no such object,
// provider_denied when it does; a listing that fails is that failure. Any other failed read is
// provider_unavailable.
func (a *Artifacts) Result(ctx context.Context, key string) ([]byte, error) {
	if !resultKey.MatchString(key) {
		return nil, fail(domain.InvalidInput)
	}
	read, err := a.object(ctx, key, RuntimeOutputMaxBytes, "")
	if err == nil {
		return read.body, nil
	}
	code := errorCode(err)
	if code == "NoSuchKey" || code == "NotFound" {
		return nil, nil
	}
	if code != "AccessDenied" {
		return nil, fail(domain.ProviderUnavailable)
	}
	list, cancel := context.WithTimeout(ctx, objectTimeout)
	defer cancel()
	listed, err := a.client.ListObjectsV2(list, &s3.ListObjectsV2Input{
		Bucket: aws.String(a.bucket), Prefix: aws.String(key), MaxKeys: aws.Int32(1),
	})
	if err != nil {
		return nil, err
	}
	if !slices.ContainsFunc(listed.Contents, func(item s3types.Object) bool { return aws.ToString(item.Key) == key }) {
		return nil, nil
	}
	return nil, fail(domain.ProviderDenied)
}

// InitializeLocal creates the bucket with versioning on an explicit plain-HTTP development endpoint
// (not_ready otherwise); a bucket that already exists is kept. Installation buckets are made by the
// deployment, never here.
func (a *Artifacts) InitializeLocal(ctx context.Context) error {
	endpoint, err := url.Parse(a.endpoint)
	if a.endpoint == "" || err != nil || endpoint.Scheme != "http" {
		return fail(domain.NotReady)
	}
	if _, err := a.client.CreateBucket(ctx, &s3.CreateBucketInput{Bucket: aws.String(a.bucket)}); err != nil {
		if code := errorCode(err); code != "BucketAlreadyOwnedByYou" && code != "BucketAlreadyExists" {
			return err
		}
	}
	_, err = a.client.PutBucketVersioning(ctx, &s3.PutBucketVersioningInput{
		Bucket:                  aws.String(a.bucket),
		VersioningConfiguration: &s3types.VersioningConfiguration{Status: s3types.BucketVersioningStatusEnabled},
	})
	return err
}
