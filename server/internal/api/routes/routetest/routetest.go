// Package routetest gives the route tests the Go application over a canonical store of their own on the local
// DynamoDB Local, as tests/support/fixtures.ts gives the TypeScript tests theirs: an installation operator with the
// token test-admin-token, a source provider that answers as the fixture's does, requests sent as the fixture's
// call sends them, and the fixture's helpers to add users and create projects. It is imported by tests only.
package routetest

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/access"
	"github.com/haandol/milo/server/internal/api/apitest"
	"github.com/haandol/milo/server/internal/api/application"
	"github.com/haandol/milo/server/internal/api/auth"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/api/services"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// AdminToken is the installation operator's token.
const AdminToken = "test-admin-token"

// WebOrigin is the browser origin the application accepts unless the options name another.
const WebOrigin = "http://127.0.0.1:4312"

// Sha is the fixture's commit name of a text: the first 40 hex digits of its SHA-256.
func Sha(text string) string {
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:])[:40]
}

// Base is the default branch head of every fixture repository.
var Base = Sha("base")

// Options configure a Fixture.
type Options struct {
	LongWork bool
	// WebOrigin is the accepted browser origin; WebOrigin when empty.
	WebOrigin string
	// Identity is the Cognito sign-in made over the fixture's store; local tokens without one.
	Identity func(s *store.Store, now func() int64) *auth.Identity
	// Events and Runner are the tracker connectors and the runner; none when nil.
	Events platform.EventPort
	Runner runtimeplatform.Runner
	// Concurrency is the installation concurrency; 2 when zero, as the TypeScript fixture's.
	Concurrency int
	// Now starts the clock; the system time when zero.
	Now int64
	// Wake is the change announcement, made as the production API makes it (see platform.TrackWorkChanges);
	// none when nil.
	Wake func(ctx context.Context) error
}

// Fixture is one test's application.
type Fixture struct {
	t        *testing.T
	DB       *apitest.Database
	Store    *store.Store
	Ctx      *platform.Context
	Services *services.Services
	App      *httpapp.App
	Access   *access.Access
	Source   *Source
	Actor    *cstore.User
	clock    sync.Mutex
	now      int64
}

// Now is the fixture's clock in milliseconds.
func (f *Fixture) Now() int64 {
	f.clock.Lock()
	defer f.clock.Unlock()
	if f.now == 0 {
		return time.Now().UnixMilli()
	}
	return f.now
}

// SetNow stands the clock at now (milliseconds); 0 lets it follow the system time.
func (f *Fixture) SetNow(now int64) {
	f.clock.Lock()
	f.now = now
	f.clock.Unlock()
}

// New is the application of a test's own store with the operator and its token recorded.
func New(t *testing.T, options Options) *Fixture {
	t.Helper()
	db := apitest.NewDatabase(t)
	s := db.Store()
	f := &Fixture{t: t, DB: db, Store: s, Source: &Source{}, now: options.Now}
	created := f.Now()
	f.Actor = &cstore.User{ID: "admin", ProjectID: auth.Installation, CreatedAt: float64(created), UpdatedAt: float64(created),
		Name: "Test operator", Operator: true, Enabled: true}
	f.put("users", jsjson.Obj("id", "admin", "projectId", auth.Installation, "revision", 0, "createdAt", created,
		"updatedAt", created, "name", "Test operator", "operator", true, "enabled", true), AdminToken)
	concurrency := options.Concurrency
	if concurrency == 0 {
		concurrency = 2
	}
	ctx, err := services.NewContext(platform.Dependencies{Store: s, Source: f.Source, Events: options.Events, Runner: options.Runner,
		Origins: []string{"https://api.github.com", "https://codecommit.ap-northeast-1.amazonaws.com"}, Concurrency: concurrency,
		Now: f.Now})
	if err != nil {
		t.Fatal(err)
	}
	f.Ctx = ctx
	if f.Services, err = services.New(ctx); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = f.Services.Close(context.Background()) })
	origin := options.WebOrigin
	if origin == "" {
		origin = WebOrigin
	}
	accessOptions := access.Options{Store: s, Now: f.Now}
	if options.Identity != nil {
		accessOptions.Identity = options.Identity(s, f.Now)
	}
	appOptions := httpapp.Options{WebOrigins: []string{origin}, Now: func() time.Time { return time.UnixMilli(f.Now()) }}
	if options.Wake != nil {
		appOptions.Wake, appOptions.Changes = options.Wake, platform.TrackWorkChanges
	}
	f.App, f.Access = application.New(appOptions, accessOptions, f.Services, routes.Options{LongWork: options.LongWork})
	return f
}

func (f *Fixture) put(kind store.Kind, record *jsjson.Object, token string) {
	f.t.Helper()
	if err := f.Store.Atomic(context.Background(), func(ctx context.Context) error {
		if _, err := f.Store.Put(ctx, kind, jsjson.MustStringify(record), 0); err != nil {
			return err
		}
		if token == "" {
			return nil
		}
		return f.Store.AddToken(ctx, token, mustString(record, "id"), nil)
	}); err != nil {
		f.t.Fatal(err)
	}
}

func mustString(object *jsjson.Object, key string) string {
	value, _ := object.String(key)
	return value
}

// AddUser records an enabled user who is no operator, with the token test-<id>-token, as the fixture's
// addUser does.
func (f *Fixture) AddUser(id string) *cstore.User {
	f.t.Helper()
	f.put("users", jsjson.Obj("id", id, "projectId", auth.Installation, "revision", 0, "createdAt", f.Actor.CreatedAt,
		"updatedAt", f.Actor.UpdatedAt, "name", id, "operator", false, "enabled", true), "test-"+id+"-token")
	return &cstore.User{ID: id, ProjectID: auth.Installation, CreatedAt: f.Actor.CreatedAt, UpdatedAt: f.Actor.UpdatedAt,
		Name: id, Operator: false, Enabled: true}
}

// Response is an application answer.
type Response struct {
	httpapp.Result
	t testing.TB
}

// Value is the body parsed as JSON.
func (r Response) Value() any {
	r.t.Helper()
	value, err := jsjson.ParseBytes(r.Body)
	if err != nil {
		r.t.Fatalf("body %q: %v", r.Body, err)
	}
	return value
}

// Object is the body parsed as a JSON object.
func (r Response) Object() *jsjson.Object {
	r.t.Helper()
	object, ok := r.Value().(*jsjson.Object)
	if !ok {
		r.t.Fatalf("body %s is no object", r.Body)
	}
	return object
}

// ErrorCode is the code of a failure body, "" for another body.
func (r Response) ErrorCode() string {
	var failure struct {
		Error struct {
			Code string `json:"code"`
		} `json:"error"`
	}
	_ = json.Unmarshal(r.Body, &failure)
	return failure.Error.Code
}

// Expect fails the test unless the answer has the status and, for a failure, the error code.
func (r Response) Expect(status int, code string) Response {
	r.t.Helper()
	if r.Status != status || r.ErrorCode() != code {
		r.t.Fatalf("answer %d %s, want %d %q", r.Status, r.Body, status, code)
	}
	return r
}

// Serve sends the request to the application.
func (f *Fixture) Serve(request *httpapp.Request) Response {
	return Response{f.App.Serve(context.Background(), request), f.t}
}

// Request is a request as the fixture's call sends it: to "/api"+path, with the bearer token and, with a
// payload, the JSON content type; light-my-request's default headers included.
func Request(path, method string, payload any, token string) *httpapp.Request {
	headers := map[string]string{"user-agent": "lightMyRequest", "host": "localhost:80", "authorization": "Bearer " + token}
	var body []byte
	if payload != nil {
		if text, ok := payload.(Text); ok {
			body = []byte(text)
		} else {
			body = jsjson.MustStringify(payload)
		}
		headers["content-type"] = "application/json"
		headers["content-length"] = strconv.Itoa(len(body))
	}
	return &httpapp.Request{Method: method, URL: httpapp.InjectTarget("/api" + path), Header: headers, Body: body}
}

// Text is a payload sent as written.
type Text string

// Call sends a request as the fixture's call does: payload nil for none (a jsjson value, a Go value jsjson
// writes, or Text), token AdminToken when empty.
func (f *Fixture) Call(path, method string, payload any, token string) Response {
	if token == "" {
		token = AdminToken
	}
	return f.Serve(Request(path, method, payload, token))
}

// ProjectInput is the fixture's project: GitHub team/repository with the test check and its required CI, the
// ontology off.
func ProjectInput(name, repository string) *jsjson.Object {
	return jsjson.Obj("name", name, "provider", "github", "origin", "https://api.github.com", "repository", repository,
		"branch", "main", "token", "fixture-source-secret",
		"checks", []any{jsjson.Obj("name", "test", "command", []any{"node", "--test"})}, "requiredCi", []any{"test"},
		"ontologyEnabled", false)
}

// CreateProject creates the fixture's project as the operator, with the fixture's test limits on its profile
// (30 minutes, three rounds), and answers it as created.
func (f *Fixture) CreateProject(name, repository string) *jsjson.Object {
	f.t.Helper()
	response := f.Call("/projects", "POST", ProjectInput(name, repository), "")
	if response.Status != 201 {
		f.t.Fatalf("project creation %d %s", response.Status, response.Body)
	}
	project := response.Object()
	profileID, _ := project.String("profileId")
	if err := f.Store.Atomic(context.Background(), func(ctx context.Context) error {
		raw, err := f.Store.Require(ctx, "profiles", profileID)
		if err != nil {
			return err
		}
		profile, _ := jsjson.ParseBytes(raw)
		object := profile.(*jsjson.Object)
		revision, _ := object.Number("revision")
		object.Set("limits", jsjson.Obj("activeMs", 30*60*1000, "rounds", 3))
		_, err = f.Store.Put(ctx, "profiles", jsjson.MustStringify(object), int64(revision))
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	return project
}

// Record is a stored record as a JSON object, nil when there is none.
func (f *Fixture) Record(kind store.Kind, id string) *jsjson.Object {
	f.t.Helper()
	raw, err := f.Store.Get(context.Background(), kind, id)
	if err != nil {
		f.t.Fatal(err)
	}
	if raw == nil {
		return nil
	}
	value, _ := jsjson.ParseBytes(raw)
	return value.(*jsjson.Object)
}

// Put writes a record at its revision (0 for a new one) and answers it as stored.
func (f *Fixture) Put(kind store.Kind, record *jsjson.Object) *jsjson.Object {
	f.t.Helper()
	revision, _ := record.Number("revision")
	var saved json.RawMessage
	if err := f.Store.Atomic(context.Background(), func(ctx context.Context) error {
		var err error
		saved, err = f.Store.Put(ctx, kind, jsjson.MustStringify(record), int64(revision))
		return err
	}); err != nil {
		f.t.Fatal(err)
	}
	value, _ := jsjson.ParseBytes(saved)
	return value.(*jsjson.Object)
}

// Everything is every row of the store's tables, to show a refused request changed nothing.
func (f *Fixture) Everything() string { return f.DB.Everything() }

// Source answers as the TypeScript fixture's source provider: every repository's default branch is at Base,
// every reviewer identity is one person with access, and the operations no route test needs fail as
// provider_unavailable.
type Source struct {
	mu sync.Mutex
	// Denied refuses every provider call with provider_denied.
	Denied bool
	// CannotMerge answers capabilities without merge.
	CannotMerge bool
	// Reviewers are the answers to reviewer checks by trimmed identity; unlisted ones are one person with access.
	Reviewers map[string]sourceport.ReviewerCheck
	// Verified are the identities checked, in order.
	Verified []string
	// Probes counts the probes.
	Probes int
}

var _ sourceport.Port = (*Source)(nil)

func yes() *bool { value := true; return &value }

// Probe answers the repository as the fixture names it, at Base.
func (s *Source) Probe(_ context.Context, connection sourceport.Target, _ sourceport.Credential) (*sourceport.ProbeResult, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.Probes++
	if s.Denied {
		return nil, domain.NewError(domain.ProviderDenied)
	}
	merge := !s.CannotMerge
	var strategy *cstore.CapabilitiesMergeStrategy
	if merge {
		value := cstore.ProtectedHead
		strategy = &value
	}
	repository := strings.ToLower(connection.Repository)
	return &sourceport.ProbeResult{
		RepositoryID: string(connection.Provider) + ":fixture:" + repository, Repository: repository, BranchSHA: Base,
		CloneURL: "https://example.test/repository.git",
		Capabilities: cstore.Capabilities{Read: yes(), Publish: yes(), Checks: yes(), Review: cstore.Of(true), Merge: &merge,
			MergeStrategy: strategy, Reasons: []string{}},
		EnforcedChecks: []string{"test"},
	}, nil
}

// VerifyReviewer answers the configured check, or one person with access keyed user:<name>.
func (s *Source) VerifyReviewer(_ context.Context, _ cstore.SourceConnection, _ sourceport.Credential, identity string) (*sourceport.ReviewerCheck, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.Denied {
		return nil, domain.NewError(domain.ProviderDenied)
	}
	s.Verified = append(s.Verified, identity)
	name := jsjson.Trim(identity)
	if answer, ok := s.Reviewers[name]; ok {
		if answer.DisplayName == "" {
			answer.DisplayName = name
		}
		if answer.Identity == "" {
			answer.Identity = "user:" + strings.ToLower(name)
		}
		if answer.Reasons == nil {
			answer.Reasons = []string{}
		}
		return &answer, nil
	}
	return &sourceport.ReviewerCheck{Identity: "user:" + strings.ToLower(name), DisplayName: name, Person: yes(), Access: yes(),
		Reasons: []string{}}, nil
}

func unavailable() error { return domain.NewError(domain.ProviderUnavailable) }

func (s *Source) Snapshot(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*rt.RuntimeSnapshot, error) {
	return nil, unavailable()
}
func (s *Source) Pull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, unavailable()
}
func (s *Source) FindPull(context.Context, sourceport.Target, sourceport.Credential, string) (*cstore.RemotePull, error) {
	return nil, nil
}
func (s *Source) BranchPulls(context.Context, cstore.SourceConnection, sourceport.Credential, string) ([]sourceport.BranchPull, error) {
	return nil, unavailable()
}
func (s *Source) ReadBranch(context.Context, cstore.SourceConnection, sourceport.Credential, string) (*string, error) {
	return nil, nil
}
func (s *Source) ContainsCommit(context.Context, cstore.SourceConnection, sourceport.Credential, string, string) (*bool, error) {
	return nil, nil
}
func (s *Source) Publish(context.Context, cstore.SourceConnection, sourceport.Credential, sourceport.PublishInput, sourceport.Authorize) (*cstore.RemotePull, error) {
	return nil, unavailable()
}
func (s *Source) RerunChecks(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) ([]string, error) {
	return nil, unavailable()
}
func (s *Source) CIFailures(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) ([]sourceport.CIFailure, error) {
	return nil, unavailable()
}
func (s *Source) SetTierLabel(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *reviewtier.Tier, sourceport.Authorize) error {
	return unavailable()
}
func (s *Source) UpsertTierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, *string, string, sourceport.Authorize) (string, error) {
	return "", unavailable()
}
func (s *Source) ReviewState(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string) (*sourceport.PullReviewState, error) {
	return nil, unavailable()
}
func (s *Source) RequestReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.ReviewRequest, sourceport.Authorize) error {
	return unavailable()
}
func (s *Source) WithdrawReview(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return unavailable()
}
func (s *Source) TierComment(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull) (*sourceport.TierComment, error) {
	return nil, nil
}
func (s *Source) Merge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, []string, sourceport.Authorize) error {
	return unavailable()
}
func (s *Source) CancelMerge(context.Context, cstore.SourceConnection, sourceport.Credential, *cstore.RemotePull, sourceport.Authorize) error {
	return unavailable()
}
