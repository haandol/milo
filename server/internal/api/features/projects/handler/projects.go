package projectshandler

import (
	"context"
	"encoding/json"
	"slices"

	factoryloopdomain "github.com/haandol/milo/server/internal/api/features/factory-loop/domain"
	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/approval"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/domain/sourceproviders"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// defaultProfileName is the name of the profile a project starts with.
const defaultProfileName = "기본 프로파일"

// defaultStages are the stages a project's first profile runs.
var defaultStages = []domain.Stage{"baseline", "ontology", "analysis", "decision", "change"}

// ReviewerID is the one reviewer record per project member, so a member links at most one provider identity.
func ReviewerID(projectID, userID string) string {
	return platform.Hash(projectID + ":reviewer:" + userID)
}

// Projects are the project services: connecting and reconnecting a repository, its members and reviewers, an
// administrator's profile revisions and the selection of the active profile.
type Projects struct {
	ctx       *platform.Context
	approvals profilehandler.DecisionApprovals
}

var _ profilehandler.DefinitionProjects = (*Projects)(nil)

// NewProjects returns the project services of the context; approvals are the decision approval rules the
// workflow check of a profile reads (see Approvals).
func NewProjects(c *platform.Context, approvals profilehandler.DecisionApprovals) *Projects {
	return &Projects{ctx: c, approvals: approvals}
}

var _ profilehandler.DecisionApprovals = (*Approvals)(nil)

func invariant(condition bool, code domain.Code) error {
	if condition {
		return nil
	}
	return fail(code)
}

func textOf(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

// stored is a record both as its contract type and as its JSON object in stored key order.
type stored[T any] struct {
	Value  *T
	Object *jsjson.Object
}

func storedOf[T any](kind store.Kind, raw json.RawMessage) (stored[T], error) {
	value, err := decode[T](kind, raw)
	if err != nil {
		return stored[T]{}, err
	}
	object, err := record(raw)
	if err != nil {
		return stored[T]{}, err
	}
	return stored[T]{Value: value, Object: object}, nil
}

func (p *Projects) require(ctx context.Context, kind store.Kind, id string) (json.RawMessage, error) {
	return p.ctx.Store.Require(ctx, kind, id)
}

func requireStored[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (stored[T], error) {
	raw, err := s.Require(ctx, kind, id)
	if err != nil {
		return stored[T]{}, err
	}
	return storedOf[T](kind, raw)
}

func getStored[T any](ctx context.Context, s platform.StateStore, kind store.Kind, id string) (*stored[T], error) {
	raw, err := s.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	value, err := storedOf[T](kind, raw)
	return &value, err
}

func listStored[T any](ctx context.Context, s platform.StateStore, kind store.Kind, projectID *string) ([]stored[T], error) {
	raws, err := s.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	values := make([]stored[T], 0, len(raws))
	for _, raw := range raws {
		value, err := storedOf[T](kind, raw)
		if err != nil {
			return nil, err
		}
		values = append(values, value)
	}
	return values, nil
}

// project is the project the actor holds at least the minimum role in, read after the admission check.
func (p *Projects) project(ctx context.Context, actorID, id string, minimum cstore.RoleEnum) (stored[cstore.Project], error) {
	if _, err := p.ctx.Project(ctx, actorID, id, minimum); err != nil {
		return stored[cstore.Project]{}, err
	}
	return requireStored[cstore.Project](ctx, p.ctx.Store, "projects", id)
}

func (p *Projects) put(ctx context.Context, kind store.Kind, object *jsjson.Object, expected float64) (json.RawMessage, error) {
	return p.ctx.Store.Put(ctx, kind, jsjson.MustStringify(object), int64(expected))
}

// epochMoved is the project record with its authority epoch moved on, updated now.
func (p *Projects) epochMoved(project stored[cstore.Project]) *jsjson.Object {
	return project.Object.Clone().Set("authorityEpoch", project.Value.AuthorityEpoch+1).Set("updatedAt", p.ctx.Now())
}

// cancelRuns records a cancellation request on every run of the project in one of the statuses.
func (p *Projects) cancelRuns(ctx context.Context, projectID string, statuses ...cstore.RunStatus) error {
	runs, err := listStored[cstore.RunsClass](ctx, p.ctx.Store, "runs", &projectID)
	if err != nil {
		return err
	}
	for _, run := range runs {
		if slices.Contains(statuses, run.Value.Status) {
			if _, err := p.put(ctx, "runs", budget.CancellationRequested(run.Object.Clone(), run.Value, float64(p.ctx.Now()), false).Set("updatedAt", p.ctx.Now()), run.Value.Revision); err != nil {
				return err
			}
		}
	}
	return nil
}

// staleBaseline marks the project's adopted baseline stale, invalidated by what changed; only an administrator
// adopts again.
func (p *Projects) staleBaseline(ctx context.Context, id string, invalidatedBy string) error {
	baseline, err := requireStored[cstore.Baseline](ctx, p.ctx.Store, "baselines", id)
	if err != nil {
		return err
	}
	_, err = p.put(ctx, "baselines", baseline.Object.Clone().Set("status", "stale").Set("invalidatedBy", invalidatedBy).
		Set("updatedAt", p.ctx.Now()), baseline.Value.Revision)
	return err
}

func stringList(values []string) []any {
	items := make([]any, len(values))
	for i, value := range values {
		items[i] = value
	}
	return items
}

func readable(capabilities cstore.Capabilities) bool {
	return capabilities.Read != nil && *capabilities.Read
}

func (p *Projects) probe(ctx context.Context, target sourceport.Target, credential sourceport.Credential) (*sourceport.ProbeResult, error) {
	if p.ctx.Source == nil {
		return nil, fail(domain.NotReady)
	}
	return p.ctx.Source.Probe(ctx, target, credential)
}

// List are the projects the actor is a member of, in the order of their memberships.
func (p *Projects) List(ctx context.Context, actor *cstore.User) ([]json.RawMessage, error) {
	if _, err := p.ctx.User(ctx, actor.ID); err != nil {
		return nil, err
	}
	memberships, err := listStored[cstore.Membership](ctx, p.ctx.Store, "memberships", nil)
	if err != nil {
		return nil, err
	}
	projects := []json.RawMessage{}
	for _, membership := range memberships {
		if membership.Value.UserID != actor.ID {
			continue
		}
		raw, err := p.require(ctx, "projects", membership.Value.ProjectID)
		if err != nil {
			return nil, err
		}
		projects = append(projects, raw)
	}
	return projects, nil
}

func checkObjects(checks []check) []any {
	items := make([]any, len(checks))
	for i, item := range checks {
		items[i] = jsjson.Obj("name", item.Name, "command", stringList(item.Command))
		if item.Kind != "" {
			items[i].(*jsjson.Object).Set("kind", item.Kind)
		}
		if item.TimeoutMS != 0 {
			items[i].(*jsjson.Object).Set("timeoutMs", float64(item.TimeoutMS))
		}
	}
	return items
}

// Create connects a project (raw is a jsjson value) and answers it as stored. Only an installation operator
// may, only to an origin the installation allows, and only after the provider confirmed read access with the
// given credential; nothing is stored before. The project starts with the default profile (the registered checks
// and required CI as given, default limits), manual review mode and the ontology as asked (on by default), and
// its credential is sealed apart from project data. A project or profile record with that credential (or a value
// the installation registered) in any of its text is refused with invalid_input, and nothing is stored.
func (p *Projects) Create(ctx context.Context, actor *cstore.User, raw any) (json.RawMessage, error) {
	c := p.ctx
	input, err := ParseProjectInput(raw)
	if err != nil {
		return nil, err
	}
	operator := func(ctx context.Context) error {
		user, err := c.User(ctx, actor.ID)
		if err != nil {
			return err
		}
		return invariant(user.Operator, domain.Forbidden)
	}
	if err := operator(ctx); err != nil {
		return nil, err
	}
	origin, _ := urlOrigin(input.Origin)
	if err := invariant(slices.Contains(c.Origins, origin), domain.InvalidInput); err != nil {
		return nil, err
	}
	credential := store.Credential{Token: input.Token}
	if input.Provider == string(cstore.Codecommit) {
		credential = store.Credential{Token: DelegationCredential(input.RoleARN, input.ExternalID)}
	}
	target := sourceport.Target{SourceConnection: cstore.SourceConnection{Provider: cstore.Provider(input.Provider),
		Origin: input.Origin, Repository: input.Repository, Branch: input.Branch}, RequiredCI: input.RequiredCI}
	probe, err := p.probe(ctx, target, platform.SourceCredential(credential))
	if err != nil {
		return nil, err
	}
	if err := invariant(readable(probe.Capabilities), domain.ProviderDenied); err != nil {
		return nil, err
	}
	id, err := platform.RandomUUID()
	if err != nil {
		return nil, err
	}
	credentialID, err := platform.RandomUUID()
	if err != nil {
		return nil, err
	}
	checks := make([]domain.DevelopmentCheck, len(input.Checks))
	for i, item := range input.Checks {
		checks[i] = domain.DevelopmentCheck{Name: item.Name, Command: item.Command}
	}
	profileEntity, err := c.Entity(id, "")
	if err != nil {
		return nil, err
	}
	stages := make([]any, len(defaultStages))
	for i, stage := range defaultStages {
		stages[i] = string(stage)
	}
	profile := profileEntity.Object().Set("name", defaultProfileName).Set("checks", checkObjects(input.Checks)).
		Set("requiredCi", stringList(input.RequiredCI)).
		Set("limits", jsjson.Obj("activeMs", float64(domain.DefaultLimits.ActiveMS), "rounds", float64(domain.DefaultLimits.Rounds))).
		Set("stages", stages).Set("workflow", defaultWorkflowObject(defaultStages, checks)).Set("harnessInstructions", "").
		Set("extensions", []any{}).Set("compatible", true).Set("validated", true).Set("parentId", nil)
	if _, err := profilehandler.ValidatedWorkflow(profile); err != nil {
		return nil, err
	}
	projectEntity, err := c.Entity(id, id)
	if err != nil {
		return nil, err
	}
	project := projectEntity.Object().Set("name", input.Name).
		Set("connection", jsjson.Obj("provider", input.Provider, "origin", origin, "repository", probe.Repository,
			"repositoryId", probe.RepositoryID, "cloneUrl", probe.CloneURL, "branch", input.Branch, "credentialId", credentialID,
			"capabilities", platform.CapabilitiesObject(probe.Capabilities))).
		Set("status", string(cstore.ProjectStatusActive)).Set("profileId", profileEntity.ID).Set("baselineId", nil).
		Set("ontologyEnabled", input.OntologyEnabled).Set("authorityEpoch", 1.0)
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, "project.created", id, func(ctx context.Context) error {
		if err := operator(ctx); err != nil {
			return err
		}
		if err := c.Store.SaveSecret(ctx, id, credentialID, credential); err != nil {
			return err
		}
		if err := platform.AssertNoProjectSecret(ctx, c.Store, id, jsjson.Obj("project", project, "profile", profile)); err != nil {
			return err
		}
		if _, err := p.put(ctx, "profiles", profile, 0); err != nil {
			return err
		}
		membership, err := c.Entity(id, platform.MembershipID(id, actor.ID))
		if err != nil {
			return err
		}
		if _, err := p.put(ctx, "memberships", membership.Object().Set("userId", actor.ID).Set("role", string(cstore.Admin)), 0); err != nil {
			return err
		}
		saved, err = p.put(ctx, "projects", project, 0)
		return err
	})
	return saved, err
}

// Change is an administrator's change of the project's status or ontology setting at its revision (raw is a
// jsjson value: revision, and optionally status and ontologyEnabled), answered as stored. Any change moves the
// project's authority epoch. A project no longer active requests the cancellation of its queued, running and
// externally waiting runs in the same transaction.
func (p *Projects) Change(ctx context.Context, actor *cstore.User, id string, raw any) (json.RawMessage, error) {
	var revision int64
	var status *string
	var ontology *bool
	err := strict(raw, fields{
		"revision": revisionField(&revision),
		"status": func(value any) error {
			if absent(value) {
				return nil
			}
			text, ok := value.(string)
			if !ok || (text != "active" && text != "paused" && text != "disconnected") {
				return invalid()
			}
			status = &text
			return nil
		},
		"ontologyEnabled": booleanField(&ontology),
	})
	if err != nil {
		return nil, err
	}
	c := p.ctx
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, "project.changed", id, func(ctx context.Context) error {
		project, err := p.project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if err := invariant(int64(project.Value.Revision) == revision, domain.Conflict); err != nil {
			return err
		}
		updated := project.Object.Clone()
		if status != nil {
			updated.Set("status", *status)
		}
		if ontology != nil {
			updated.Set("ontologyEnabled", *ontology)
		}
		updated.Set("authorityEpoch", project.Value.AuthorityEpoch+1).Set("updatedAt", c.Now())
		if saved, err = p.put(ctx, "projects", updated, float64(revision)); err != nil {
			return err
		}
		if final, _ := updated.String("status"); final != string(cstore.ProjectStatusActive) {
			return p.cancelRuns(ctx, id, cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingExternal)
		}
		return nil
	})
	return saved, err
}

// Reconnect is an administrator's reconnection of the project at its revision (raw is a jsjson value: revision,
// branch, and a replacement credential of the connection's provider), answered as stored. It preserves
// repository identity: the provider must answer for the same repository with read access. It retires work tied
// to the old branch or credential: the adopted baseline goes stale and unfinished runs are asked to stop. A
// branch that holds one of the project's secrets, a replacement credential included, is refused with
// invalid_input, and neither the connection nor the replacement is stored.
func (p *Projects) Reconnect(ctx context.Context, actor *cstore.User, id string, raw any) (json.RawMessage, error) {
	var revision int64
	var branch string
	var token, role, external *string
	err := strict(raw, fields{
		"revision":   revisionField(&revision),
		"branch":     textField(&branch, 1, 200),
		"token":      optionalText(&token, func(out *string) func(any) error { return textField(out, 1, 8000) }),
		"roleArn":    optionalText(&role, func(out *string) func(any) error { return patterned(nil, sourceproviders.RoleARN, 2048)(out) }),
		"externalId": optionalText(&external, func(out *string) func(any) error { return patterned(nil, sourceproviders.ExternalID, 0)(out) }),
	})
	if err != nil {
		return nil, err
	}
	c := p.ctx
	observed, err := p.project(ctx, actor.ID, id, cstore.Admin)
	if err != nil {
		return nil, err
	}
	connection := observed.Value.Connection
	if err := invariant(slices.Contains(platform.ActiveSourceProviders, connection.Provider), domain.NotReady); err != nil {
		return nil, err
	}
	// A replacement credential must match the connection's provider; partial role edits are rejected.
	matches := role == nil && external == nil
	if connection.Provider == cstore.Codecommit {
		matches = token == nil && (role != nil || external == nil)
	}
	if err := invariant(matches, domain.InvalidInput); err != nil {
		return nil, err
	}
	var replacement *store.Credential
	switch {
	case token != nil:
		replacement = &store.Credential{Token: *token}
	case role != nil:
		replacement = &store.Credential{Token: DelegationCredential(*role, external)}
	}
	credential := store.Credential{}
	if replacement != nil {
		credential = *replacement
	} else if credential, err = c.Store.Secret(ctx, id, connection.CredentialID); err != nil {
		return nil, err
	}
	// A branch holding a stored secret is refused before the provider is asked about it.
	if err := platform.AssertNoProjectSecret(ctx, c.Store, id, branch); err != nil {
		return nil, err
	}
	profile, err := requireStored[cstore.Profile](ctx, c.Store, "profiles", observed.Value.ProfileID)
	if err != nil {
		return nil, err
	}
	asked := connection
	asked.Branch = branch
	probe, err := p.probe(ctx, sourceport.Target{SourceConnection: asked, RequiredCI: profile.Value.RequiredCi}, platform.SourceCredential(credential))
	if err != nil {
		return nil, err
	}
	if err := invariant(probe.RepositoryID == connection.RepositoryID && readable(probe.Capabilities), domain.ProviderDenied); err != nil {
		return nil, err
	}
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, "project.reconnected", id, func(ctx context.Context) error {
		current, err := p.project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if err := invariant(int64(current.Value.Revision) == revision, domain.Conflict); err != nil {
			return err
		}
		credentialID := current.Value.Connection.CredentialID
		if replacement != nil {
			if credentialID, err = platform.RandomUUID(); err != nil {
				return err
			}
			if err := c.Store.SaveSecret(ctx, id, credentialID, credential); err != nil {
				return err
			}
		}
		connection, _ := current.Object.Object("connection")
		reconnected := current.Object.Clone().
			Set("connection", connection.Clone().Set("branch", branch).Set("credentialId", credentialID).
				Set("capabilities", platform.CapabilitiesObject(probe.Capabilities))).
			Set("status", string(cstore.ProjectStatusActive)).Set("authorityEpoch", current.Value.AuthorityEpoch+1).
			Set("updatedAt", c.Now())
		// A branch is used as written, so one holding a secret is refused rather than redacted.
		if err := platform.AssertNoProjectSecret(ctx, c.Store, id, reconnected); err != nil {
			return err
		}
		if baseline := textOf(current.Value.BaselineID); baseline != "" {
			// The adoption was reviewed under the old connection; only an administrator adopts again.
			if err := p.staleBaseline(ctx, baseline, "connection"); err != nil {
				return err
			}
		}
		if err := p.cancelRuns(ctx, id, cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingUser, cstore.AwaitingExternal); err != nil {
			return err
		}
		saved, err = p.put(ctx, "projects", reconnected, float64(revision))
		return err
	})
	return saved, err
}

// FeedbackInput is a contributor's feedback on a run, pull request, policy or request of the project.
type FeedbackInput struct {
	// TargetType is run, pull, policy or request.
	TargetType string
	TargetID   string
	Body       string
}

var feedbackKinds = map[string]store.Kind{"run": "runs", "pull": "pulls", "policy": "policies", "request": "requests"}

// Feedback records a contributor's feedback on a run, pull request, policy or request of the project, with the
// project's secrets redacted from its body, and answers it as stored. A target of another project is not_found.
func (p *Projects) Feedback(ctx context.Context, actor *cstore.User, projectID string, input FeedbackInput) (json.RawMessage, error) {
	c := p.ctx
	var saved json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "feedback.created", input.TargetID, func(ctx context.Context) error {
		if _, err := c.Project(ctx, actor.ID, projectID, cstore.Contributor); err != nil {
			return err
		}
		kind, ok := feedbackKinds[input.TargetType]
		if !ok {
			return invalid()
		}
		target, err := requireStored[struct {
			ProjectID string `json:"projectId"`
		}](ctx, c.Store, kind, input.TargetID)
		if err != nil {
			return err
		}
		if err := invariant(target.Value.ProjectID == projectID, domain.NotFound); err != nil {
			return err
		}
		body, err := c.Store.Redact(ctx, projectID, input.Body)
		if err != nil {
			return err
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		saved, err = p.put(ctx, "feedback", entity.Object().Set("targetType", input.TargetType).Set("targetId", input.TargetID).
			Set("body", body).Set("authorId", actor.ID), 0)
		return err
	})
	return saved, err
}

// AgentEnabled is an installation operator's stop of the installation agent or its permission to act again
// (raw is a jsjson value: enabled and the agent user's revision), answered as stored. A stopped agent is refused
// from its next request, as every request reads its user again, and its queued work no longer runs under its
// authority. Only a person who is an installation operator may do this, and only for the agent's user; the
// agent itself never can.
func (p *Projects) AgentEnabled(ctx context.Context, operator *cstore.User, id string, raw any) (json.RawMessage, error) {
	if err := invariant(operator.Operator && (operator.Agent == nil || !*operator.Agent), domain.Forbidden); err != nil {
		return nil, err
	}
	var enabled *bool
	var revision int64
	err := strict(raw, fields{
		"enabled": func(value any) error {
			if absent(value) {
				return invalid()
			}
			return booleanField(&enabled)(value)
		},
		"revision": revisionField(&revision),
	})
	if err != nil {
		return nil, err
	}
	action := "installation_agent.disabled"
	if *enabled {
		action = "installation_agent.enabled"
	}
	c := p.ctx
	var saved json.RawMessage
	err = c.Write(ctx, operator.ID, "installation", action, id, func(ctx context.Context) error {
		agent, err := getStored[cstore.User](ctx, c.Store, "users", id)
		if err != nil {
			return err
		}
		if err := invariant(agent != nil && agent.Value.ProjectID == "installation" && agent.Value.Agent != nil && *agent.Value.Agent, domain.NotFound); err != nil {
			return err
		}
		if err := invariant(int64(agent.Value.Revision) == revision, domain.Conflict); err != nil {
			return err
		}
		saved, err = p.put(ctx, "users", agent.Object.Clone().Set("enabled", *enabled).Set("updatedAt", c.Now()), agent.Value.Revision)
		return err
	})
	return saved, err
}

// Member is an administrator's change of a user's membership: role nil removes it (never the administrator's
// own), otherwise it is set to the role. A designation as domain expert left out keeps the current one; a viewer
// is never one. A removed member's provider identity no longer counts as a reviewer. Any change moves the
// project's authority epoch.
func (p *Projects) Member(ctx context.Context, actor *cstore.User, id, userID string, role *cstore.RoleEnum, domainExpert *bool) error {
	c := p.ctx
	return c.Write(ctx, actor.ID, id, "membership.changed", userID, func(ctx context.Context) error {
		project, err := p.project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if _, err := c.Named(ctx, userID); err != nil {
			return err
		}
		memberID := platform.MembershipID(id, userID)
		current, err := getStored[cstore.Membership](ctx, c.Store, "memberships", memberID)
		if err != nil {
			return err
		}
		if role == nil {
			if err := invariant(userID != actor.ID, domain.InvalidInput); err != nil {
				return err
			}
			if err := c.Store.RemoveMembership(ctx, memberID); err != nil {
				return err
			}
			// A former member's provider identity can no longer count as a reviewer.
			reviewer, err := getStored[cstore.ProjectReviewer](ctx, c.Store, "reviewers", ReviewerID(id, userID))
			if err != nil {
				return err
			}
			if reviewer != nil && reviewer.Value.Status == cstore.ProjectReviewerStatusActive {
				if _, err := p.put(ctx, "reviewers", reviewer.Object.Clone().Set("status", string(cstore.ProjectReviewerStatusRemoved)).
					Set("updatedAt", c.Now()), reviewer.Value.Revision); err != nil {
					return err
				}
			}
		} else {
			var object *jsjson.Object
			expected := 0.0
			expert := false
			if current != nil {
				object, expected = current.Object.Clone(), current.Value.Revision
				expert = current.Value.DomainExpert != nil && *current.Value.DomainExpert
			} else {
				entity, err := c.Entity(id, memberID)
				if err != nil {
					return err
				}
				object = entity.Object()
			}
			if domainExpert != nil {
				expert = *domainExpert
			}
			// Omitted designation keeps the current value; viewers cannot confirm business meaning.
			object.Set("userId", userID).Set("role", string(*role)).Set("domainExpert", *role != cstore.Viewer && expert)
			if _, err := p.put(ctx, "memberships", object, expected); err != nil {
				return err
			}
		}
		_, err = p.put(ctx, "projects", p.epochMoved(project), project.Value.Revision)
		return err
	})
}

// ReviewerInput is the provider identity to link to a member, nil to remove the link, and the commit emails the
// member's commits carry.
type ReviewerInput struct {
	Identity     *string
	CommitEmails []string
}

// Reviewer links one provider identity to one project member of any role, or removes the link, and answers the
// reviewer record as stored. Only an administrator may do either. Registration needs a connected project and an
// existing member before the provider is asked; the provider must then answer that the identity is one person
// who can reach the repository (a shared identity is invalid_input, one without access provider_denied), and an
// unverifiable answer rejects it (not_ready). The person each identity names and commit emails stay unique across
// active reviewers: identities compare without case, and IAM Identity Center sessions of one account compare by
// session name whatever their permission set, so a member re-registering under another permission set stays
// the same reviewer while another member cannot claim that person. A registration whose identity, name or
// commit emails hold one of the project's secrets is refused with invalid_input, before the provider is asked
// when a person wrote it. The installation agent is no person, so registering it is refused with invalid_input
// too, before the provider is asked. Removal never contacts the provider. Either moves the project's authority
// epoch.
func (p *Projects) Reviewer(ctx context.Context, actor *cstore.User, id, userID string, input ReviewerInput) (json.RawMessage, error) {
	c := p.ctx
	observed, err := c.Project(ctx, actor.ID, id, cstore.Admin)
	if err != nil {
		return nil, err
	}
	var check *sourceport.ReviewerCheck
	if input.Identity != nil {
		// A disconnected or retired connection, or a non-member, is refused without a provider call.
		if err := invariant(observed.Status != cstore.Disconnected &&
			slices.Contains(platform.ActiveSourceProviders, observed.Connection.Provider), domain.NotReady); err != nil {
			return nil, err
		}
		membership, err := c.Store.Get(ctx, "memberships", platform.MembershipID(id, userID))
		if err != nil {
			return nil, err
		}
		if err := invariant(membership != nil, domain.NotFound); err != nil {
			return nil, err
		}
		user, err := getStored[cstore.User](ctx, c.Store, "users", userID)
		if err != nil {
			return nil, err
		}
		if err := invariant(user == nil || user.Value.Agent == nil || !*user.Value.Agent, domain.InvalidInput); err != nil {
			return nil, err
		}
		// An identity or commit email holding a secret is refused before the provider is asked about it.
		if err := platform.AssertNoProjectSecret(ctx, c.Store, id,
			jsjson.Obj("identity", *input.Identity, "commitEmails", stringList(input.CommitEmails))); err != nil {
			return nil, err
		}
		secret, err := c.Store.Secret(ctx, id, observed.Connection.CredentialID)
		if err != nil {
			return nil, err
		}
		if c.Source == nil {
			return nil, fail(domain.NotReady)
		}
		if check, err = c.Source.VerifyReviewer(ctx, observed.Connection, platform.SourceCredential(secret), *input.Identity); err != nil {
			return nil, err
		}
		// A definite shared identity is invalid input and a definite lack of access is a denial; anything the
		// provider left unanswered stays unverified.
		if err := invariant(check.Person == nil || *check.Person, domain.InvalidInput); err != nil {
			return nil, err
		}
		if err := invariant(check.Access == nil || *check.Access, domain.ProviderDenied); err != nil {
			return nil, err
		}
		if err := invariant(check.Person != nil && check.Access != nil, domain.NotReady); err != nil {
			return nil, err
		}
	}
	emails := []string{}
	for _, email := range input.CommitEmails {
		normalized := js.ToLowerCase(jsjson.Trim(email))
		if !slices.Contains(emails, normalized) {
			emails = append(emails, normalized)
		}
	}
	action := "reviewer.removed"
	if check != nil {
		action = "reviewer.registered"
	}
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, action, userID, func(ctx context.Context) error {
		project, err := p.project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if err := invariant(project.Value.Connection.RepositoryID == observed.Connection.RepositoryID &&
			project.Value.Connection.CredentialID == observed.Connection.CredentialID, domain.Conflict); err != nil {
			return err
		}
		key := ReviewerID(id, userID)
		current, err := getStored[cstore.ProjectReviewer](ctx, c.Store, "reviewers", key)
		if err != nil {
			return err
		}
		if check == nil {
			if err := invariant(current != nil && current.Value.Status == cstore.ProjectReviewerStatusActive, domain.NotFound); err != nil {
				return err
			}
			if saved, err = p.put(ctx, "reviewers", current.Object.Clone().Set("status", string(cstore.ProjectReviewerStatusRemoved)).
				Set("updatedAt", c.Now()), current.Value.Revision); err != nil {
				return err
			}
		} else {
			if err := invariant(project.Value.Status != cstore.Disconnected, domain.NotReady); err != nil {
				return err
			}
			membership, err := c.Store.Get(ctx, "memberships", platform.MembershipID(id, userID))
			if err != nil {
				return err
			}
			if err := invariant(membership != nil, domain.NotFound); err != nil {
				return err
			}
			person := approval.ReviewerPerson(check.Identity)
			same := func(identity string) bool { return approval.ReviewerPerson(identity) == person }
			// Replacing a member's identity is an explicit removal followed by a new registration.
			if err := invariant(current == nil || current.Value.Status != cstore.ProjectReviewerStatusActive || same(current.Value.Identity), domain.Conflict); err != nil {
				return err
			}
			reviewers, err := listStored[cstore.ProjectReviewer](ctx, c.Store, "reviewers", &id)
			if err != nil {
				return err
			}
			for _, other := range reviewers {
				if other.Value.Status != cstore.ProjectReviewerStatusActive || other.Value.UserID == userID {
					continue
				}
				if same(other.Value.Identity) || slices.ContainsFunc(other.Value.CommitEmails, func(email string) bool { return slices.Contains(emails, email) }) {
					return fail(domain.Conflict)
				}
			}
			var registered *jsjson.Object
			expected := 0.0
			if current != nil {
				registered, expected = current.Object.Clone(), current.Value.Revision
			} else {
				entity, err := c.Entity(id, key)
				if err != nil {
					return err
				}
				registered = entity.Object()
			}
			registered.Set("userId", userID).Set("provider", string(project.Value.Connection.Provider)).Set("identity", check.Identity).
				Set("displayName", check.DisplayName).Set("commitEmails", stringList(emails)).
				Set("status", string(cstore.ProjectReviewerStatusActive)).Set("updatedAt", c.Now())
			// Identities and commit emails are matched as written, so one holding a secret is refused.
			if err := platform.AssertNoProjectSecret(ctx, c.Store, id, registered); err != nil {
				return err
			}
			if saved, err = p.put(ctx, "reviewers", registered, expected); err != nil {
				return err
			}
		}
		_, err = p.put(ctx, "projects", p.epochMoved(project), project.Value.Revision)
		return err
	})
	return saved, err
}

// Revise is an administrator's own revision of the project's profile (input is a jsjson value without the
// record fields), stored at the project revision expected and answered as stored. It never sets factory
// settings, which come from the repository's MILO.md: the settings carry over from the profile it revises (its
// parentId, when that is the project's), and so does template treatment, only for instructions it carries on
// unchanged, so text an administrator writes stays plain.
func (p *Projects) Revise(ctx context.Context, actor *cstore.User, id string, input *jsjson.Object, expected int64) (json.RawMessage, error) {
	c := p.ctx
	if _, err := c.Project(ctx, actor.ID, id, cstore.Admin); err != nil {
		return nil, err
	}
	var base *stored[cstore.Profile]
	if parentID, _ := input.String("parentId"); parentID != "" {
		parent, err := getStored[cstore.Profile](ctx, c.Store, "profiles", parentID)
		if err != nil {
			return nil, err
		}
		if parent != nil && parent.Value.ProjectID == id {
			base = parent
		}
	}
	candidate := input.Clone()
	if base != nil {
		if factory, ok := base.Object.Get("factory"); ok && jsjson.Truthy(factory) {
			candidate.Set("factory", factory)
		}
	}
	instructions, _ := input.Get("harnessInstructions")
	template := base != nil && base.Value.InstructionsTemplate != nil && *base.Value.InstructionsTemplate &&
		base.Value.HarnessInstructions == instructions
	candidate.Set("instructionsTemplate", template)
	return p.Profile(ctx, actor, id, candidate, expected, nil)
}

// Profile stores a validated profile candidate (a jsjson value) for project id at the project revision expected
// and answers it as stored. alongside, when given, runs in the same transaction once the candidate is stored, so
// a write that must go with it holds or fails with it: when it fails, nothing is stored.
func (p *Projects) Profile(ctx context.Context, actor *cstore.User, id string, input *jsjson.Object, expected int64,
	alongside func(ctx context.Context, profile json.RawMessage) error) (json.RawMessage, error) {
	c := p.ctx
	observed, err := c.Project(ctx, actor.ID, id, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := invariant(int64(observed.Revision) == expected, domain.Conflict); err != nil {
		return nil, err
	}
	candidate, issues := profilehandler.ParseCandidate(input)
	if issues != nil {
		return nil, invalid()
	}
	if err := profilehandler.AssertNoExtensions(stringsOf(member(candidate, "extensions"))); err != nil {
		return nil, err
	}
	workflow, err := profilehandler.ValidatedWorkflow(candidate)
	if err != nil {
		return nil, err
	}
	snapshot, err := profilehandler.WorkflowSource(ctx, c, actor.ID, observed, &workflow)
	if err != nil {
		return nil, err
	}
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, "profile.created", id, func(ctx context.Context) error {
		project, err := c.Project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if err := invariant(int64(project.Revision) == expected, domain.Conflict); err != nil {
			return err
		}
		if err := profilehandler.AssertCandidateContent(ctx, c, id, candidate); err != nil {
			return err
		}
		if parentID, ok := candidate.String("parentId"); ok {
			parent, err := requireStored[cstore.Profile](ctx, c.Store, "profiles", parentID)
			if err != nil {
				return err
			}
			if err := invariant(parent.Value.ProjectID == id, domain.NotFound); err != nil {
				return err
			}
		}
		if err := profilehandler.AssertWorkflowCompatible(ctx, c, p.approvals, project, &workflow, snapshot); err != nil {
			return err
		}
		entity, err := c.Entity(id, "")
		if err != nil {
			return err
		}
		profile := entity.Object()
		for _, key := range candidate.Keys() {
			value, _ := candidate.Get(key)
			profile.Set(key, value)
		}
		profile.Set("workflow", workflowObject(workflow)).Set("compatible", true).Set("validated", true)
		if saved, err = p.put(ctx, "profiles", profile, 0); err != nil {
			return err
		}
		if alongside != nil {
			return alongside(ctx, saved)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}

func stringsOf(value any) []string {
	items, _ := value.([]any)
	out := make([]string, 0, len(items))
	for _, item := range items {
		text, _ := item.(string)
		out = append(out, text)
	}
	return out
}

// DefinitionHold is why a profile holding the factory definition may not be selected on the profile route, or
// "" when it may: a definition an improvement batch changed activates only through that batch's bundle (see
// factoryloophandler.BatchDefinitionHold). Whether a candidate's commit holds a batch's merge commit is read from
// the provider; a failed read fails the judgement.
func (p *Projects) DefinitionHold(ctx context.Context, projectID string, definition profilehandler.HeldDefinition) (string, error) {
	return factoryloophandler.BatchDefinitionHold(ctx, p.ctx, projectID, definition, p.ancestry(ctx, projectID, map[string]*bool{}, true))
}

// ancestry is the provider's answer whether one version's history in the project's repository holds a commit,
// each kept in known once read. With read false nothing is read: an answer known lacks is unknown (nil).
func (p *Projects) ancestry(ctx context.Context, projectID string, known map[string]*bool, read bool) factoryloopdomain.CommitAncestry {
	return func(version, commit string) (*bool, error) {
		key := version + ":" + commit
		if _, ok := known[key]; read && !ok {
			project, err := requireStored[cstore.Project](ctx, p.ctx.Store, "projects", projectID)
			if err != nil {
				return nil, err
			}
			credential, err := p.ctx.Store.Secret(ctx, projectID, project.Value.Connection.CredentialID)
			if err != nil {
				return nil, err
			}
			if p.ctx.Source == nil {
				return nil, fail(domain.NotReady)
			}
			held, err := p.ctx.Source.ContainsCommit(ctx, project.Value.Connection, platform.SourceCredential(credential), version, commit)
			if err != nil {
				return nil, err
			}
			known[key] = held
		}
		return known[key], nil
	}
}

// BatchPullsToRead are the ids of the pull requests Milo records open of undecided improvement batches that
// change the factory definition, which an observation of the default branch reads before judging a definition
// there (see factoryloophandler.BatchPullsToRead).
func (p *Projects) BatchPullsToRead(ctx context.Context, projectID string) ([]string, error) {
	pulls, err := factoryloophandler.BatchPullsToRead(ctx, p.ctx, projectID)
	if err != nil {
		return nil, err
	}
	ids := make([]string, len(pulls))
	for i, pull := range pulls {
		ids[i] = pull.ID
	}
	return ids, nil
}

// assertSelectable refuses (factoryloopdomain.BatchDefinitionHeld) selecting a profile that holds a factory
// definition an improvement batch changed, judged against the default branch's definition as Milo last recorded
// it: the observation that recorded it read the batches' pull requests first, and what a batch's commits wrote is
// held whatever Milo recorded of its pull request. Whether a candidate's commit holds a batch's merge commit comes
// from contains.
func (p *Projects) assertSelectable(ctx context.Context, projectID string, profile *cstore.Profile, contains factoryloopdomain.CommitAncestry) error {
	source, ok := profile.Source.Get()
	if !ok || source.Path != domain.FactoryPath {
		return nil
	}
	recorded, err := getStored[cstore.FactoryDefinitionRecord](ctx, p.ctx.Store, "factoryDefinitions", profilehandler.FactoryDefinitionRecordID(projectID))
	if err != nil {
		return err
	}
	var branch *string
	if recorded != nil {
		branch = recorded.Value.Digest
	}
	profileID := profile.ID
	held, err := factoryloophandler.BatchDefinitionHold(ctx, p.ctx, projectID, profilehandler.HeldDefinition{Digest: source.Digest,
		ProfileID: &profileID, BranchDigest: branch, ContentDigest: source.ContentDigest}, contains)
	if err != nil {
		return err
	}
	if held != "" {
		return factoryloopdomain.BatchDefinitionHeld{}
	}
	return nil
}

// ActivateProfile is an administrator's selection of the stored profile profileID at the project revision
// expected, answered as the project stored. Selection revalidates reviewed candidates against current authority
// and evidence without rewriting frozen runs; a target of a pending coordinated change is not selected on its
// own. A definition an improvement batch changed is never selected here, before or after its comparison: only
// that batch's bundle activates it. In the same transaction an activated improvement batch whose definition it
// replaces stops being adopted: rolled back when the selection is the profile that batch replaced, superseded
// otherwise; and an adopted baseline reviewed under other harness instructions goes stale. The commit history a
// hold judgement needs is read from the provider before the transaction; the judgement inside it reads none, and
// what it would need beyond that is unknown.
func (p *Projects) ActivateProfile(ctx context.Context, actor *cstore.User, id, profileID string, expected int64) (json.RawMessage, error) {
	c := p.ctx
	observed, err := c.Project(ctx, actor.ID, id, cstore.Admin)
	if err != nil {
		return nil, err
	}
	if err := invariant(int64(observed.Revision) == expected, domain.Conflict); err != nil {
		return nil, err
	}
	reviewed, err := requireStored[cstore.Profile](ctx, c.Store, "profiles", profileID)
	if err != nil {
		return nil, err
	}
	if err := profilehandler.AssertIndependentAdoption(ctx, c, id, profileID); err != nil {
		return nil, err
	}
	if err := invariant(reviewed.Value.ProjectID == id, domain.NotFound); err != nil {
		return nil, err
	}
	// An extension reference is the reason shown, whatever else the stored profile lacks.
	if err := profilehandler.AssertNoExtensions(reviewed.Value.Extensions); err != nil {
		return nil, err
	}
	if err := invariant(reviewed.Value.Compatible && reviewed.Value.Validated, domain.NotReady); err != nil {
		return nil, err
	}
	known := map[string]*bool{}
	if err := p.assertSelectable(ctx, id, reviewed.Value, p.ancestry(ctx, id, known, true)); err != nil {
		return nil, err
	}
	workflow, err := profilehandler.ValidatedWorkflow(reviewed.Object)
	if err != nil {
		return nil, err
	}
	snapshot, err := profilehandler.WorkflowSource(ctx, c, actor.ID, observed, &workflow)
	if err != nil {
		return nil, err
	}
	var saved json.RawMessage
	err = c.Write(ctx, actor.ID, id, "profile.activated", profileID, func(ctx context.Context) error {
		project, err := p.project(ctx, actor.ID, id, cstore.Admin)
		if err != nil {
			return err
		}
		if err := invariant(int64(project.Value.Revision) == expected, domain.Conflict); err != nil {
			return err
		}
		profile, err := requireStored[cstore.Profile](ctx, c.Store, "profiles", profileID)
		if err != nil {
			return err
		}
		if err := profilehandler.AssertIndependentAdoption(ctx, c, id, profileID); err != nil {
			return err
		}
		if err := invariant(profile.Value.ProjectID == id, domain.NotFound); err != nil {
			return err
		}
		if err := invariant(profile.Value.Revision == reviewed.Value.Revision, domain.Conflict); err != nil {
			return err
		}
		if err := invariant(profile.Value.Compatible && profile.Value.Validated, domain.NotReady); err != nil {
			return err
		}
		if err := profilehandler.AssertNoExtensions(profile.Value.Extensions); err != nil {
			return err
		}
		if err := p.assertSelectable(ctx, id, profile.Value, p.ancestry(ctx, id, known, false)); err != nil {
			return err
		}
		if err := profilehandler.AssertWorkflowCompatible(ctx, c, p.approvals, project.Value, &workflow, snapshot); err != nil {
			return err
		}
		previous, err := requireStored[cstore.Profile](ctx, c.Store, "profiles", project.Value.ProfileID)
		if err != nil {
			return err
		}
		// An activated improvement batch whose definition this selection replaces is rolled back or superseded.
		if err := factoryloophandler.BatchesDeactivated(ctx, c, id, project.Value.ProfileID, profileID, actor.ID); err != nil {
			return err
		}
		if baseline := textOf(project.Value.BaselineID); previous.Value.HarnessInstructions != profile.Value.HarnessInstructions && baseline != "" {
			// The adoption was reviewed under other harness instructions; only an administrator adopts again.
			if err := p.staleBaseline(ctx, baseline, "harness"); err != nil {
				return err
			}
		}
		saved, err = p.put(ctx, "projects", project.Object.Clone().Set("profileId", profileID).
			Set("authorityEpoch", project.Value.AuthorityEpoch+1).Set("updatedAt", c.Now()), float64(expected))
		return err
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}

// workflowObject is a validated workflow as core's workflow schema yields it, in its key order.
func workflowObject(workflow rt.Workflow) *jsjson.Object {
	entries := make([]any, len(workflow.Entries))
	for i, entry := range workflow.Entries {
		entries[i] = jsjson.Obj("stage", string(entry.Stage), "stepId", entry.StepID)
	}
	steps := make([]any, len(workflow.Steps))
	for i, step := range workflow.Steps {
		steps[i] = jsjson.Obj("id", step.ID, "stage", string(step.Stage), "purpose", step.Purpose,
			"responsibility", step.Responsibility, "inputs", stringList(step.Inputs), "outputs", stringList(step.Outputs),
			"preconditions", jsjson.Texts(step.Preconditions), "requiredChecks", runtimeChecks(step.RequiredChecks),
			"stopRules", jsjson.Texts(step.StopRules), "contextIds", stringList(step.ContextIDS), "ruleIds", stringList(step.RuleIDS),
			"adrPaths", stringList(step.AdrPaths), "decisionIds", stringList(step.DecisionIDS))
	}
	handoffs := make([]any, len(workflow.Handoffs))
	for i, handoff := range workflow.Handoffs {
		handoffs[i] = jsjson.Obj("from", handoff.From, "to", handoff.To, "artifacts", stringList(handoff.Artifacts))
	}
	object := jsjson.Obj("entries", entries, "steps", steps, "handoffs", handoffs)
	if references := workflow.References; references != nil {
		value := jsjson.Obj("baseline", jsjson.Obj("id", references.Baseline.ID, "revision", float64(references.Baseline.Revision),
			"sourceSha", references.Baseline.SourceSHA))
		if references.Ontology != nil {
			value.Set("ontology", jsjson.Obj("id", references.Ontology.ID, "revision", float64(references.Ontology.Revision)))
		}
		adrs := make([]any, len(references.Adrs))
		for i, evidence := range references.Adrs {
			adrs[i] = jsjson.Obj("path", evidence.Path, "digest", evidence.Digest, "quote", evidence.Quote)
		}
		decisions := make([]any, len(references.Decisions))
		for i, decision := range references.Decisions {
			decisions[i] = jsjson.Obj("id", decision.ID, "revision", float64(decision.Revision), "digest", decision.Digest)
		}
		value.Set("contextIds", stringList(references.ContextIDS)).Set("ruleIds", stringList(references.RuleIDS)).
			Set("adrs", adrs).Set("decisions", decisions)
		object.Set("references", value)
	}
	return object
}

func runtimeChecks(checks []rt.Check) []any {
	items := make([]any, len(checks))
	for i, item := range checks {
		items[i] = jsjson.Obj("name", item.Name, "command", stringList(item.Command))
	}
	return items
}

// defaultWorkflowObject is the workflow the stages and checks generate, as core's defaultWorkflow builds it, in
// its key order.
func defaultWorkflowObject(stages []domain.Stage, checks []domain.DevelopmentCheck) *jsjson.Object {
	workflow := domain.DefaultWorkflow(stages, checks)
	entries := make([]any, len(workflow.Entries))
	for i, entry := range workflow.Entries {
		entries[i] = jsjson.Obj("stage", string(entry.Stage), "stepId", entry.StepID)
	}
	steps := make([]any, len(workflow.Steps))
	for i, step := range workflow.Steps {
		steps[i] = jsjson.Obj("purpose", step.Purpose, "responsibility", step.Responsibility, "inputs", stringList(step.Inputs),
			"outputs", stringList(step.Outputs), "preconditions", jsjson.Texts(step.Preconditions), "stopRules", jsjson.Texts(step.StopRules),
			"id", step.ID, "stage", string(step.Stage), "requiredChecks", runtimeChecks(step.RequiredChecks),
			"contextIds", stringList(step.ContextIDS), "ruleIds", stringList(step.RuleIDS), "adrPaths", stringList(step.AdrPaths),
			"decisionIds", stringList(step.DecisionIDS))
	}
	return jsjson.Obj("entries", entries, "steps", steps, "handoffs", []any{})
}
