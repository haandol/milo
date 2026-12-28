package platform

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"reflect"

	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/platform/telemetry"
	"github.com/haandol/milo/server/internal/connectors/events"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runcost"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// StateStore is the canonical store every API feature reads and writes: entity documents, the project audit
// log, sealed credentials with their redaction, and session tokens.
type StateStore interface {
	Get(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	Require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error)
	GetMany(ctx context.Context, kind store.Kind, ids []string) (map[string]json.RawMessage, error)
	Page(ctx context.Context, kind store.Kind, projectID *string, after string, limit int) ([]json.RawMessage, error)
	List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error)
	Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error)
	Atomic(ctx context.Context, operation func(ctx context.Context) error) error
	Revisions(ctx context.Context, kind store.Kind, id, projectID string, after int64, limit int) ([]json.RawMessage, error)
	RemoveMembership(ctx context.Context, id string) error
	Audit(ctx context.Context, projectID, actorID, action, targetID string, at int64) error
	History(ctx context.Context, projectID string, after int64, limit int) ([]store.AuditEntry, error)
	RecentHistory(ctx context.Context, projectID string, limit int) ([]store.AuditEntry, error)
	SaveSecret(ctx context.Context, projectID, id string, credential store.Credential) error
	Secret(ctx context.Context, projectID, id string) (store.Credential, error)
	SecretOwner(ctx context.Context, id string) (string, error)
	Redactor(ctx context.Context, projectID string) (func(string) string, error)
	Redact(ctx context.Context, projectID, text string) (string, error)
	Fingerprint(purpose, value string) string
	RegisterSensitiveValue(value string)
	AddToken(ctx context.Context, token, userID string, expiresAt *int64) error
	Authenticate(ctx context.Context, token string, now int64) (json.RawMessage, error)
	RevokeToken(ctx context.Context, token string) error
	TokenExists(ctx context.Context, token string) (bool, error)
}

var _ StateStore = (*store.Store)(nil)

// EventPort is the tracker connectors: polls, ticket reads and ticket write-back.
type EventPort interface {
	Capabilities(provider string) events.Capabilities
	Poll(ctx context.Context, connection cstore.EventConnection, credential events.Credential, options events.PollOptions) (*events.PollResult, error)
	FetchIssues(ctx context.Context, connection cstore.EventConnection, credential events.Credential, objectIDs []string,
		identifiers map[string]string, timeoutMS *float64) ([]events.IncomingEvent, error)
	TicketAccess(ctx context.Context, connection cstore.EventConnection, credential events.Credential) (events.TicketAccess, error)
	TicketWrite(ctx context.Context, connection cstore.EventConnection, credential events.Credential, input events.TicketWrite,
		sending events.TicketTransitionSending) (events.TicketWriteOutcome, error)
	TicketReview(ctx context.Context, connection cstore.EventConnection, credential events.Credential,
		input events.TicketReviewWrite) (events.TicketReviewWriteResult, error)
}

var _ EventPort = (*events.Connector)(nil)

// DecisionBasis is the part of a request's analysed scope its decisions and work rest on, with the adopted
// model's relevant meaning: a JSON value, or nil when the scope cannot be resolved. request and ontology are
// records as stored (ontology nil when there is none). The requests feature owns the rule.
type DecisionBasis func(request, ontology *jsjson.Object) any

// Dependencies are what a Context is made of.
type Dependencies struct {
	Store  StateStore
	Source sourceport.Port
	Events EventPort
	Runner runtimeplatform.Runner
	// Origins are the browser origins the API accepts.
	Origins []string
	// Now is the clock in milliseconds since the epoch; the system clock when nil.
	Now func() int64
	// ControlGuard checks a worker's lease authority at each admission; ordinary API contexts have none.
	ControlGuard func(ctx context.Context) error
	// Telemetry is the operator telemetry; nil exports nothing and leaves dashboard metrics unknown.
	Telemetry telemetry.Port
	// Concurrency is the installation-wide concurrent work the operator chose (1 to MaxConcurrency); 0 is
	// DefaultConcurrency.
	Concurrency int
	// OperationsLog receives operational log entries; nil drops them.
	OperationsLog func(entry OperationsLogEntry)
	// DecisionBasis is the requests feature's rule a request's basis rests on; without it a request's basis is
	// not_ready.
	DecisionBasis DecisionBasis
	// CanaryProject is the project the operator named for the factory canary; empty leaves the canary off.
	CanaryProject string
	// Prices are the installation's prices a run's cost is estimated with when it ends; while any is unset no
	// amount is estimated.
	Prices runcost.Prices
	// DailyTokenLimit is the installation's rolling token cap the operator chose (1 to MaxDailyTokenLimit); 0 is
	// DefaultDailyTokenLimit.
	DailyTokenLimit float64
	// Namespace is the installation's namespace, which its own resources' names begin with; empty is
	// DefaultNamespace.
	Namespace string
}

// Context is what every API feature works through: the canonical store (read through a tick's snapshot while
// one runs), the source, tracker and runner ports, the clock, telemetry and the operational log, and the
// authority checks. Roles are read from current state at each admission; a frozen job never carries
// authority.
type Context struct {
	Store     StateStore
	Source    sourceport.Port
	Events    EventPort
	Runner    runtimeplatform.Runner
	Origins   []string
	Now       func() int64
	Telemetry telemetry.Port
	// Concurrency is the installation-wide concurrent work.
	Concurrency int
	// CanaryProject is the factory canary's project; empty while the canary is off.
	CanaryProject string
	// Prices are the installation's prices the write that ends a run freezes its cost estimate at.
	Prices runcost.Prices
	// DailyTokenLimit is the installation's rolling token cap: while its runs recorded this many tokens within
	// DailyTokenWindowMS, no new work is assigned.
	DailyTokenLimit float64
	// Namespace is the installation's namespace; its own alarms are named `<Namespace>-…`.
	Namespace string
	// RunEnded observes, once its transaction committed, each run a write through Store ended (see
	// frozenCost); the composition sets it. Observation only: it never fails the write.
	RunEnded func(ctx context.Context, run *cstore.RunsClass)

	snapshot      *SnapshotStore
	controlGuard  func(ctx context.Context) error
	operationsLog func(entry OperationsLogEntry)
	decisionBasis DecisionBasis
}

// snapshotState is the store a Context reads: lists through the tick snapshot, everything else as the store.
type snapshotState struct {
	StateStore
	snapshot *SnapshotStore
	// owner is the context whose prices and run-end observer the store's run writes use.
	owner *Context
}

func (s snapshotState) List(ctx context.Context, kind store.Kind, projectID *string) ([]json.RawMessage, error) {
	return s.snapshot.List(ctx, kind, projectID)
}

func (s snapshotState) Put(ctx context.Context, kind store.Kind, value json.RawMessage, expected int64) (json.RawMessage, error) {
	if kind == "runs" {
		return s.putRun(ctx, value, expected)
	}
	return s.snapshot.Put(ctx, kind, value, expected)
}

func (s snapshotState) Atomic(ctx context.Context, operation func(ctx context.Context) error) error {
	return s.atomic(ctx, operation)
}

// NewContext makes the context of the dependencies. A concurrency outside 1 to MaxConcurrency, and a daily
// token limit that is no integer from 1 to MaxDailyTokenLimit, are refused.
func NewContext(dependencies Dependencies) (*Context, error) {
	concurrency := dependencies.Concurrency
	if concurrency == 0 {
		concurrency = DefaultConcurrency
	}
	if concurrency < 1 || concurrency > MaxConcurrency {
		return nil, ErrConcurrency
	}
	dailyTokens := dependencies.DailyTokenLimit
	if dailyTokens == 0 {
		dailyTokens = DefaultDailyTokenLimit
	}
	if dailyTokens < 1 || dailyTokens > MaxDailyTokenLimit || dailyTokens != math.Trunc(dailyTokens) {
		return nil, ErrDailyTokenLimit
	}
	namespace := dependencies.Namespace
	if namespace == "" {
		namespace = DefaultNamespace
	}
	snapshot := NewSnapshotStore(dependencies.Store)
	c := &Context{
		Events:          dependencies.Events,
		Origins:         dependencies.Origins,
		Now:             dependencies.Now,
		Telemetry:       dependencies.Telemetry,
		Concurrency:     concurrency,
		CanaryProject:   dependencies.CanaryProject,
		Prices:          dependencies.Prices,
		DailyTokenLimit: dailyTokens,
		Namespace:       namespace,
		snapshot:        snapshot,
		controlGuard:    dependencies.ControlGuard,
		operationsLog:   dependencies.OperationsLog,
		decisionBasis:   dependencies.DecisionBasis,
	}
	c.Store = snapshotState{StateStore: dependencies.Store, snapshot: snapshot, owner: c}
	if c.Now == nil {
		c.Now = systemNow
	}
	if c.Telemetry == nil {
		c.Telemetry = telemetry.Disabled{}
	}
	if dependencies.Source != nil {
		c.Source = &contextSource{ctx: c, port: dependencies.Source}
	}
	if dependencies.Runner != nil {
		c.Runner = contractRunner{runner: dependencies.Runner}
	}
	return c, nil
}

func fail(code domain.Code) error { return domain.NewError(code) }

// decode reads a stored record of kind into its contract type.
func decode[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

// record reads a stored record as a JSON object in its stored key order.
func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	return object, nil
}

// Entity is the identity and timestamps every record starts with.
type Entity struct {
	ID        string
	ProjectID string
	Revision  int64
	CreatedAt int64
	UpdatedAt int64
}

// Object is the entity as the first keys of a record: id, projectId, revision, createdAt, updatedAt.
func (e Entity) Object() *jsjson.Object {
	return jsjson.Obj("id", e.ID, "projectId", e.ProjectID, "revision", e.Revision, "createdAt", e.CreatedAt, "updatedAt", e.UpdatedAt)
}

// Entity is a new record's identity in the project, created and updated now; id is a new UUID when empty.
func (c *Context) Entity(projectID, id string) (Entity, error) {
	if id == "" {
		var err error
		if id, err = RandomUUID(); err != nil {
			return Entity{}, err
		}
	}
	return Entity{ID: id, ProjectID: projectID, CreatedAt: c.Now(), UpdatedAt: c.Now()}, nil
}

// Reading runs work, a dispatcher tick, on one read of the canonical work list (see SnapshotStore): what it
// lists through Store is read once and again only after it wrote that kind; transactions still read and check
// the store itself.
func (c *Context) Reading(ctx context.Context, work func(ctx context.Context) error) error {
	return c.snapshot.Reading(ctx, work)
}

// CheckControl checks a worker's lease authority at admission; an ordinary API context admits.
func (c *Context) CheckControl(ctx context.Context) error {
	if c.controlGuard == nil {
		return nil
	}
	return c.controlGuard(ctx)
}

// User is the enabled user with the id; a missing or disabled one is unauthenticated.
func (c *Context) User(ctx context.Context, id string) (*cstore.User, error) {
	raw, err := c.Store.Get(ctx, "users", id)
	if err != nil {
		return nil, err
	}
	if raw == nil {
		return nil, fail(domain.Unauthenticated)
	}
	user, err := decode[cstore.User]("users", raw)
	if err != nil {
		return nil, err
	}
	if !user.Enabled {
		return nil, fail(domain.Unauthenticated)
	}
	return user, nil
}

// Named is the enabled user a caller names, for example as a member or an assignee. A missing or disabled one is
// not found: it says nothing about the caller's own sign-in.
func (c *Context) Named(ctx context.Context, id string) (*cstore.User, error) {
	user, err := c.User(ctx, id)
	if failure, ok := errors.AsType[*domain.Error](err); ok && failure.Code == domain.Unauthenticated {
		return nil, fail(domain.NotFound)
	}
	return user, err
}

// MembershipID is the membership record of a user in a project.
func MembershipID(projectID, userID string) string { return Hash(projectID + ":" + userID) }

func (c *Context) membership(ctx context.Context, projectID, userID string) (*cstore.Membership, error) {
	raw, err := c.Store.Get(ctx, "memberships", MembershipID(projectID, userID))
	if err != nil || raw == nil {
		return nil, err
	}
	return decode[cstore.Membership]("memberships", raw)
}

// Role is the current role of an enabled actor in a project; an actor without one is forbidden.
func (c *Context) Role(ctx context.Context, actorID, projectID string) (cstore.RoleEnum, error) {
	if _, err := c.User(ctx, actorID); err != nil {
		return "", err
	}
	membership, err := c.membership(ctx, projectID, actorID)
	if err != nil {
		return "", err
	}
	if membership == nil {
		return "", fail(domain.Forbidden)
	}
	return membership.Role, nil
}

var roleRanks = map[cstore.RoleEnum]int{cstore.Viewer: 0, cstore.Contributor: 1, cstore.Admin: 2}

// Project is the project the actor holds at least the minimum role in, read after the admission check;
// lower roles are forbidden.
func (c *Context) Project(ctx context.Context, actorID, id string, minimum cstore.RoleEnum) (*cstore.Project, error) {
	if err := c.CheckControl(ctx); err != nil {
		return nil, err
	}
	role, err := c.Role(ctx, actorID, id)
	if err != nil {
		return nil, err
	}
	if roleRanks[role] < roleRanks[minimum] {
		return nil, fail(domain.Forbidden)
	}
	raw, err := c.Store.Require(ctx, "projects", id)
	if err != nil {
		return nil, err
	}
	return decode[cstore.Project]("projects", raw)
}

// BusinessModelOwner is the project whose business-model meaning the actor owns: an administrator, or a
// contributor the administrators designated a domain expert.
func (c *Context) BusinessModelOwner(ctx context.Context, actorID, projectID string) (*cstore.Project, error) {
	project, err := c.Project(ctx, actorID, projectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	membership, err := c.membership(ctx, projectID, actorID)
	if err != nil {
		return nil, err
	}
	if membership == nil || (membership.Role != cstore.Admin && (membership.DomainExpert == nil || !*membership.DomainExpert)) {
		return nil, fail(domain.Forbidden)
	}
	return project, nil
}

// Administrator is an enabled human administrator of the project, whose current authority background
// preparation such as a baseline candidate or a model re-evaluation runs under; nil when the project has none.
// The installation agent is never one: what Milo does on its own is never recorded as the agent's, and while
// the agent is the project's only administrator that work waits for a person.
func (c *Context) Administrator(ctx context.Context, projectID string) (*cstore.User, error) {
	members, err := c.Store.List(ctx, "memberships", &projectID)
	if err != nil {
		return nil, err
	}
	for _, raw := range members {
		member, err := decode[cstore.Membership]("memberships", raw)
		if err != nil {
			return nil, err
		}
		if member.Role != cstore.Admin {
			continue
		}
		stored, err := c.Store.Get(ctx, "users", member.UserID)
		if err != nil {
			return nil, err
		}
		if stored == nil {
			continue
		}
		user, err := decode[cstore.User]("users", stored)
		if err != nil {
			return nil, err
		}
		if user.Enabled && (user.Agent == nil || !*user.Agent) {
			return user, nil
		}
	}
	return nil, nil
}

// OnBehalfOf is whom Milo's own work for something a user set up, such as a tracker connection's polls and the
// requests its tickets become, acts as: that user, unless it is the installation agent, which never acts for
// Milo; then the project's human administrator (see Administrator). Without one the work is forbidden and
// waits for a person, as it does for an owner who lost the role.
func (c *Context) OnBehalfOf(ctx context.Context, userID, projectID string) (*cstore.User, error) {
	user, err := c.User(ctx, userID)
	if err != nil {
		return nil, err
	}
	if user.Agent == nil || !*user.Agent {
		return user, nil
	}
	admin, err := c.Administrator(ctx, projectID)
	if err != nil {
		return nil, err
	}
	if admin == nil {
		return nil, fail(domain.Forbidden)
	}
	return admin, nil
}

// OwnRequest is the project of a request whose work the actor has authority over: starting, resuming or
// cancelling its runs and reviewing or revising its decisions. The actor needs current contributor access and
// must be a project administrator, the requester or the assigned contributor. Answering clarification
// questions is narrower and excludes administrators who are neither the requester nor the assignee.
func (c *Context) OwnRequest(ctx context.Context, actorID string, request *cstore.WorkRequest) (*cstore.Project, error) {
	project, err := c.Project(ctx, actorID, request.ProjectID, cstore.Contributor)
	if err != nil {
		return nil, err
	}
	role, err := c.Role(ctx, actorID, project.ID)
	if err != nil {
		return nil, err
	}
	if role != cstore.Admin && request.InitiatorID != actorID && (request.AssigneeID == nil || *request.AssigneeID != actorID) {
		return nil, fail(domain.Forbidden)
	}
	return project, nil
}

// ActiveSourceProviders are the providers new connections and repository work use; GitLab history stays
// readable. Core's rule, defined here because no Go domain package holds the source providers yet.
var ActiveSourceProviders = []cstore.Provider{cstore.ProviderGithub, cstore.Codecommit}

// Active refuses work on a project that is not active or whose provider takes no new work (not_ready).
func (c *Context) Active(project *cstore.Project) error {
	active := false
	for _, provider := range ActiveSourceProviders {
		active = active || project.Connection.Provider == provider
	}
	if project.Status != cstore.ProjectStatusActive || !active {
		return fail(domain.NotReady)
	}
	return nil
}

// Write runs operation in one transaction after the admission check and the actor's current enablement, and
// records it in the project's audit log as the actor's action on the target.
func (c *Context) Write(ctx context.Context, actorID, projectID, action, targetID string, operation func(ctx context.Context) error) error {
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		if err := c.CheckControl(ctx); err != nil {
			return err
		}
		if _, err := c.User(ctx, actorID); err != nil {
			return err
		}
		if err := operation(ctx); err != nil {
			return err
		}
		return c.Store.Audit(ctx, projectID, actorID, action, targetID, c.Now())
	})
}

// Model is the project's current baseline and, while its ontology is on, that baseline's ontology, each as
// stored in its key order; nil when there is none.
type Model struct {
	Baseline *jsjson.Object
	Ontology *jsjson.Object
}

func (c *Context) stored(ctx context.Context, kind store.Kind, id string) (*jsjson.Object, error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return record(raw)
}

// CurrentModel is the project's current baseline and, while its ontology is on, that baseline's ontology.
func (c *Context) CurrentModel(ctx context.Context, project *cstore.Project) (Model, error) {
	var model Model
	var err error
	if project.BaselineID != nil && *project.BaselineID != "" {
		if model.Baseline, err = c.stored(ctx, "baselines", *project.BaselineID); err != nil {
			return Model{}, err
		}
	}
	if id, _ := model.Baseline.String("ontologyId"); project.OntologyEnabled && id != "" {
		if model.Ontology, err = c.stored(ctx, "ontologies", id); err != nil {
			return Model{}, err
		}
	}
	return model, nil
}

// member is an object's member, Undefined when it has none.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

// orNull is the object, or null when there is none.
func orNull(object *jsjson.Object) any {
	if object == nil {
		return nil
	}
	return object
}

// Basis is the fingerprint of the project understanding a run or decision relies on: the current baseline
// and its version, the ontology setting and, for a request (a record as stored, in its key order; nil for
// none), its analysed scope with the adopted model's contexts, rules, steps, handoffs, terms and relations
// relevant to that scope (the whole model reference when the scope cannot be resolved), plus the request
// text. Runs and decisions store it; when the current value differs, queued work is not admitted and a
// decision approved on the earlier value can no longer be reviewed or used for code work until it is
// regenerated from a fresh analysis. It is the TypeScript server's digest of the same records.
func (c *Context) Basis(ctx context.Context, project *cstore.Project, request *jsjson.Object) (string, error) {
	model, err := c.CurrentModel(ctx, project)
	if err != nil {
		return "", err
	}
	var relevant any
	if request != nil {
		if c.decisionBasis == nil {
			return "", fail(domain.NotReady)
		}
		relevant = c.decisionBasis(request, model.Ontology)
	}
	var baseline, sha any = jsjson.Undefined{}, jsjson.Undefined{}
	if model.Baseline != nil {
		baseline, sha = member(model.Baseline, "id"), member(model.Baseline, "adoptedSha")
	}
	var ontology any
	switch {
	case jsjson.Truthy(relevant):
		ontology = jsjson.Obj("enabled", project.OntologyEnabled, "relevant", relevant)
	case project.OntologyEnabled && model.Baseline != nil:
		ontology = member(model.Baseline, "ontologyId")
	case project.OntologyEnabled:
		ontology = jsjson.Undefined{}
	}
	// Incomplete scope cannot borrow an earlier semantic equality proof.
	var unverified, requested any
	if request != nil {
		if analysis := member(request, "analysis"); jsjson.Truthy(analysis) && !jsjson.Truthy(relevant) {
			unverified = jsjson.Obj("analysis", analysis, "ontology", orNull(model.Ontology))
		}
		requested = jsjson.Obj("id", member(request, "id"), "title", member(request, "title"),
			"body", member(request, "body"), "source", member(request, "source"))
	}
	return Hash(jsjson.Obj("project", project.ID, "baseline", baseline, "sha", sha, "ontology", ontology,
		"unverifiedAnalysis", unverified, "request", requested)), nil
}

// RunBasis is the current basis for a run: the project's, with the run's request when it has one.
func (c *Context) RunBasis(ctx context.Context, project *cstore.Project, run *cstore.RunsClass) (string, error) {
	var request *jsjson.Object
	if run.RequestID != nil && *run.RequestID != "" {
		raw, err := c.Store.Require(ctx, "requests", *run.RequestID)
		if err != nil {
			return "", err
		}
		if request, err = record(raw); err != nil {
			return "", err
		}
	}
	return c.Basis(ctx, project, request)
}

// Capability reasons recorded when a probe fails.
const (
	SourceDeniedReason  = "현재 소스 접근 권한이 거부되었습니다."
	SourceUnknownReason = "현재 소스 접근 능력을 확인하지 못했습니다."
)

// SourceCredential is a stored credential as the source and tracker ports take it.
func SourceCredential(credential store.Credential) sourceport.Credential {
	result := sourceport.Credential{Token: credential.Token}
	if credential.Username != nil {
		result.Username = *credential.Username
	}
	return result
}

// CurrentSource observes the provider's current branch version and capabilities for a viewer of the project
// (not_ready while it is disconnected). A failed probe replaces the recorded capabilities with unknown ones,
// read false when the provider denied access, and fails as the probe did. A repository other than the
// connected one is a conflict. Once the branch moves away from the adopted version, the adopted baseline is
// marked stale so it is never shown as current preparation.
func (c *Context) CurrentSource(ctx context.Context, actorID, projectID string) (*sourceport.ProbeResult, error) {
	project, err := c.Project(ctx, actorID, projectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	if project.Status == cstore.Disconnected {
		return nil, fail(domain.NotReady)
	}
	result, err := c.probe(ctx, project)
	if err != nil {
		var public *domain.Error
		denied := errors.As(err, &public) && public.Code == domain.ProviderDenied
		reason := SourceUnknownReason
		var read *bool
		if denied {
			reason, read = SourceDeniedReason, new(bool)
		}
		if recordErr := c.recordCapabilities(ctx, project, cstore.Capabilities{
			Read: read, Review: cstore.Null[bool](), Reasons: []string{reason},
		}); recordErr != nil {
			return nil, recordErr
		}
		return nil, err
	}
	if _, err := c.Project(ctx, actorID, projectID, cstore.Viewer); err != nil {
		return nil, err
	}
	if result.RepositoryID != project.Connection.RepositoryID {
		return nil, fail(domain.Conflict)
	}
	if err := c.recordCapabilities(ctx, project, result.Capabilities); err != nil {
		return nil, err
	}
	if project.BaselineID != nil && *project.BaselineID != "" {
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			baseline, err := c.stored(ctx, "baselines", *project.BaselineID)
			if err != nil || baseline == nil {
				return err
			}
			status, _ := baseline.String("status")
			adopted, _ := baseline.Get("adoptedSha")
			if status != "adopted" || adopted == result.BranchSHA {
				return nil
			}
			revision, _ := baseline.Number("revision")
			_, err = c.Store.Put(ctx, "baselines",
				jsjson.MustStringify(baseline.Clone().Set("status", "stale").Set("updatedAt", c.Now())), int64(revision))
			return err
		})
		if err != nil {
			return nil, err
		}
	}
	return result, nil
}

func (c *Context) probe(ctx context.Context, project *cstore.Project) (*sourceport.ProbeResult, error) {
	raw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, err
	}
	profile, err := decode[cstore.Profile]("profiles", raw)
	if err != nil {
		return nil, err
	}
	credential, err := c.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return nil, err
	}
	if c.Source == nil {
		return nil, fail(domain.NotReady)
	}
	return c.Source.Probe(ctx, sourceport.Target{SourceConnection: project.Connection, RequiredCI: profile.RequiredCi}, SourceCredential(credential))
}

// CapabilitiesObject is capabilities as a record keeps them: read, publish, checks, review (when stated), merge,
// mergeStrategy, reasons.
func CapabilitiesObject(capabilities cstore.Capabilities) *jsjson.Object {
	flag := func(value *bool) any {
		if value == nil {
			return nil
		}
		return *value
	}
	object := jsjson.Obj("read", flag(capabilities.Read), "publish", flag(capabilities.Publish), "checks", flag(capabilities.Checks))
	if capabilities.Review.Present {
		var review any
		if value, ok := capabilities.Review.Get(); ok {
			review = value
		}
		object.Set("review", review)
	}
	var strategy any
	if capabilities.MergeStrategy != nil {
		strategy = string(*capabilities.MergeStrategy)
	}
	reasons := make([]any, len(capabilities.Reasons))
	for i, reason := range capabilities.Reasons {
		reasons[i] = reason
	}
	return object.Set("merge", flag(capabilities.Merge)).Set("mergeStrategy", strategy).Set("reasons", reasons)
}

// recordCapabilities replaces the project's recorded capabilities with observed ones while its connection is
// still the observed one. Explicit pause and disconnection stay; otherwise the project is active exactly when
// it can be read. Recording other capabilities or status moves the project's authority epoch.
func (c *Context) recordCapabilities(ctx context.Context, observed *cstore.Project, capabilities cstore.Capabilities) error {
	if capabilities.Reasons == nil {
		capabilities.Reasons = []string{}
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := c.Store.Require(ctx, "projects", observed.ID)
		if err != nil {
			return err
		}
		current, err := decode[cstore.Project]("projects", raw)
		if err != nil {
			return err
		}
		identity := func(connection cstore.SourceConnection) cstore.SourceConnection {
			connection.Capabilities = cstore.Capabilities{}
			return connection
		}
		if !reflect.DeepEqual(identity(current.Connection), identity(observed.Connection)) {
			return nil
		}
		status := current.Status
		if status != cstore.ProjectStatusPaused && status != cstore.Disconnected {
			status = cstore.NeedsAttention
			if capabilities.Read != nil && *capabilities.Read {
				status = cstore.ProjectStatusActive
			}
		}
		if reflect.DeepEqual(current.Connection.Capabilities, capabilities) && current.Status == status {
			return nil
		}
		object, err := record(raw)
		if err != nil {
			return err
		}
		connection, ok := object.Object("connection")
		if !ok {
			return fail(domain.InternalError)
		}
		object = object.Clone().
			Set("connection", connection.Clone().Set("capabilities", CapabilitiesObject(capabilities))).
			Set("status", string(status)).
			Set("authorityEpoch", current.AuthorityEpoch+1).
			Set("updatedAt", c.Now())
		_, err = c.Store.Put(ctx, "projects", jsjson.MustStringify(object), int64(current.Revision))
		return err
	})
}
