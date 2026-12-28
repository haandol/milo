// Package projectsroutes serves the projects feature's routes: projects, their state, collections, revisions and
// audit, members, reviewers, factory drafts, control jobs and profiles, the installation agent's allowed writes,
// and the installation's settings and the agent's enablement.
package projectsroutes

import (
	"context"
	"encoding/json"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// visibleKinds are the kinds a project read shows, in the order the state answers them.
var visibleKinds = []string{"reviewers", "profiles", "baselines", "ontologies", "requests", "decisions", "runs", "pulls",
	"examples", "policies", "eventConnections", "eventReceipts", "feedback", "reviews", "evolutions", "evaluationCases",
	"benchmarks", "factoryDefinitions", "factoryLoopDefinitions"}

// pageSize is the page of a collection or revision read.
const pageSize = 100

// Register serves the feature's routes on the application and lets the installation agent make its writes.
func Register(h *routes.HTTP) {
	registerProjects(h)
	registerProfiles(h)
	registerInstallation(h)
	allowAgent(h)
}

func object(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	parsed, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return parsed, nil
}

// visibleRows is the projection every project read passes through: reviewer provider accounts reach every
// member, but commit author emails are personal data and reach administrators only.
func visibleRows(kind string, rows []json.RawMessage, role cstore.RoleEnum) ([]any, error) {
	out := make([]any, len(rows))
	for i, raw := range rows {
		if kind != "reviewers" || role == cstore.Admin {
			out[i] = raw
			continue
		}
		reviewer, err := object(raw)
		if err != nil {
			return nil, err
		}
		reviewer = reviewer.Clone()
		reviewer.Delete("commitEmails")
		out[i] = reviewer
	}
	return out, nil
}

// project is the project record as stored, read after the actor's access to it at the minimum role.
func project(h *routes.HTTP, r *httpapp.Request, actor *cstore.User, projectID string, minimum cstore.RoleEnum) (*cstore.Project, json.RawMessage, error) {
	c := h.Ctx()
	value, err := c.Project(r.Context(), actor.ID, projectID, minimum)
	if err != nil {
		return nil, nil, err
	}
	raw, err := c.Store.Require(r.Context(), "projects", projectID)
	return value, raw, err
}

var kindRule = routes.Enum(visibleKinds...)

// kindParams reads the route's projectId and kind parameters as the TypeScript route's schema does, before the
// actor: a kind no project read shows is invalid_input.
func kindParams(r *httpapp.Request) (string, string, error) {
	kind, _, ok := kindRule(r.Param("kind"), true)
	if !ok {
		return "", "", routes.Invalid()
	}
	return r.Param("projectId"), kind.(string), nil
}

func registerProjects(h *routes.HTTP) {
	s := h.Services
	h.Handle("GET", "/api/projects", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		raws, err := s.Projects.List(r.Context(), actor)
		if err != nil {
			return nil, err
		}
		projects := make([]any, len(raws))
		for i, raw := range raws {
			item, err := object(raw)
			if err != nil {
				return nil, err
			}
			id, _ := item.String("id")
			role, err := h.Ctx().Role(r.Context(), actor.ID, id)
			if err != nil {
				return nil, err
			}
			projects[i] = item.Clone().Set("role", string(role))
		}
		return jsjson.Obj("projects", projects), nil
	})
	h.Handle("POST", "/api/projects", func(r *httpapp.Request, w *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		created, err := s.Projects.Create(r.Context(), actor, body)
		if err != nil {
			return nil, err
		}
		w.Status(201)
		return routes.Raw(created), nil
	})
	h.Handle("PATCH", "/api/projects/:projectId", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		changed, err := s.Projects.Change(r.Context(), actor, r.Param("projectId"), body)
		if err != nil {
			return nil, err
		}
		var value cstore.Project
		if err := cstore.Decode("projects", changed, &value); err != nil {
			return nil, err
		}
		if value.Status != cstore.ProjectStatusActive {
			if err := s.Runs.InterruptProject(r.Context(), value.ID); err != nil {
				return nil, err
			}
			if err := s.Automation.StopQueued(r.Context(), actor, value.ID, nil); err != nil {
				return nil, err
			}
		}
		return routes.Raw(changed), nil
	})
	h.Handle("POST", "/api/projects/:projectId/reconnect", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		reconnected, err := s.Projects.Reconnect(r.Context(), actor, r.Param("projectId"), body)
		if err != nil {
			return nil, err
		}
		var value cstore.Project
		if err := cstore.Decode("projects", reconnected, &value); err != nil {
			return nil, err
		}
		if err := s.Runs.InterruptProject(r.Context(), value.ID); err != nil {
			return nil, err
		}
		return routes.Raw(reconnected), nil
	})
	h.Handle("GET", "/api/projects/:projectId/state", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID := r.Param("projectId")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return state(r.Context(), h, r, actor, projectID)
	})
	h.Handle("GET", "/api/projects/:projectId/collections/:kind", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID, kind, err := kindParams(r)
		if err != nil {
			return nil, err
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		c := h.Ctx()
		if _, err := c.Project(r.Context(), actor.ID, projectID, cstore.Viewer); err != nil {
			return nil, err
		}
		role, err := c.Role(r.Context(), actor.ID, projectID)
		if err != nil {
			return nil, err
		}
		query, err := routes.Loose(r.QueryValue(), routes.Field("after", routes.Default(routes.AnyString(), func() any { return "" })))
		if err != nil {
			return nil, err
		}
		after, _ := query.String("after")
		rows, err := c.Store.Page(r.Context(), store.Kind(kind), &projectID, after, pageSize)
		if err != nil {
			return nil, err
		}
		items, err := visibleRows(kind, rows, role)
		if err != nil {
			return nil, err
		}
		var next any
		if len(rows) == pageSize {
			last, err := object(rows[len(rows)-1])
			if err != nil {
				return nil, err
			}
			next, _ = last.Get("id")
		}
		return jsjson.Obj("items", items, "nextCursor", next), nil
	})
	h.Handle("GET", "/api/projects/:projectId/factory-draft", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID := r.Param("projectId")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		draft, err := s.FactoryDrafts.Get(r.Context(), actor, projectID)
		if err != nil {
			return nil, err
		}
		var value any
		if draft != nil {
			value = draft
		}
		return jsjson.Obj("draft", value), nil
	})
	h.Handle("PUT", "/api/projects/:projectId/factory-draft", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID := r.Param("projectId")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		saved, err := s.FactoryDrafts.Put(r.Context(), actor, projectID, body)
		if err != nil {
			return nil, err
		}
		return routes.Raw(saved), nil
	})
	h.Handle("GET", "/api/projects/:projectId/control-jobs/:id", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		params := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		c := h.Ctx()
		if _, err := c.Project(r.Context(), actor.ID, params.ProjectID, cstore.Viewer); err != nil {
			return nil, err
		}
		raw, err := c.Store.Require(r.Context(), "controlJobs", params.ID)
		if err != nil {
			return nil, err
		}
		job, err := object(raw)
		if err != nil {
			return nil, err
		}
		if owner, _ := job.String("projectId"); owner != params.ProjectID {
			return nil, domain.NewError(domain.NotFound)
		}
		state, _ := job.Get("state")
		var result, failure any
		if state == "completed" {
			result, _ = job.Get("result")
		}
		if code, _ := job.Get("error"); jsjson.Truthy(code) {
			text, _ := code.(string)
			failure = jsjson.Obj("code", code, "message", domain.Code(text).Message())
		}
		return jsjson.Obj("state", state, "result", result, "error", failure), nil
	})
	h.Handle("GET", "/api/projects/:projectId/audit", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID := r.Param("projectId")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		c := h.Ctx()
		if _, err := c.Project(r.Context(), actor.ID, projectID, cstore.Viewer); err != nil {
			return nil, err
		}
		query, err := routes.Loose(r.QueryValue(), routes.Field("after", routes.CoercedCount()))
		if err != nil {
			return nil, err
		}
		after, _ := query.Number("after")
		entries, err := c.Store.History(r.Context(), projectID, int64(after), store.PageSize)
		if err != nil {
			return nil, err
		}
		items := make([]any, len(entries))
		for i, entry := range entries {
			items[i] = jsjson.Obj("sequence", entry.Sequence, "actorId", entry.ActorID, "action", entry.Action,
				"targetId", entry.TargetID, "at", entry.At)
		}
		return jsjson.Obj("items", items), nil
	})
	h.Handle("GET", "/api/projects/:projectId/revisions/:kind/:id", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		projectID, kind, err := kindParams(r)
		if err != nil {
			return nil, err
		}
		id := r.Param("id")
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		c := h.Ctx()
		if _, err := c.Project(r.Context(), actor.ID, projectID, cstore.Viewer); err != nil {
			return nil, err
		}
		role, err := c.Role(r.Context(), actor.ID, projectID)
		if err != nil {
			return nil, err
		}
		query, err := routes.Loose(r.QueryValue(), routes.Field("after", routes.CoercedCount()))
		if err != nil {
			return nil, err
		}
		after, _ := query.Number("after")
		rows, err := c.Store.Revisions(r.Context(), store.Kind(kind), id, projectID, int64(after), pageSize)
		if err != nil {
			return nil, err
		}
		items, err := visibleRows(kind, rows, role)
		if err != nil {
			return nil, err
		}
		var next any
		if len(rows) == pageSize {
			last, err := object(rows[len(rows)-1])
			if err != nil {
				return nil, err
			}
			next, _ = last.Get("revision")
		}
		return jsjson.Obj("items", items, "nextCursor", next), nil
	})
	h.Handle("PUT", "/api/projects/:projectId/reviewers/:id", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		params := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("identity", routes.Nullable(routes.Trimmed(1, 2048))),
			routes.Field("commitEmails", routes.Default(routes.Array(routes.Email(254), -1, 10), func() any { return []any{} })))
		if err != nil {
			return nil, err
		}
		var reviewer projectshandler.ReviewerInput
		if identity, ok := input.String("identity"); ok {
			reviewer.Identity = &identity
		}
		emails, _ := input.Get("commitEmails")
		reviewer.CommitEmails = []string{}
		for _, email := range emails.([]any) {
			reviewer.CommitEmails = append(reviewer.CommitEmails, email.(string))
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		saved, err := s.Projects.Reviewer(r.Context(), actor, params.ProjectID, params.ID, reviewer)
		if err != nil {
			return nil, err
		}
		return routes.Raw(saved), nil
	})
	h.Handle("PUT", "/api/projects/:projectId/members/:id", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		params := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("role", routes.Nullable(routes.Enum("admin", "contributor", "viewer"))),
			routes.Field("domainExpert", routes.Optional(routes.Boolean())))
		if err != nil {
			return nil, err
		}
		var role *cstore.RoleEnum
		if name, ok := input.String("role"); ok {
			value := cstore.RoleEnum(name)
			role = &value
		}
		var expert *bool
		if value, ok := input.Get("domainExpert"); ok {
			flag := value.(bool)
			expert = &flag
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		if err := s.Projects.Member(r.Context(), actor, params.ProjectID, params.ID, role, expert); err != nil {
			return nil, err
		}
		return jsjson.Obj("ok", true), nil
	})
}

// state is the project as a management screen shows it: the project, the actor's role and domain expertise, every
// visible collection, a summary of the factory draft (every member sees that one exists; only an administrator
// reads its text), the rubric revisions with the problems activation would find, the writes an administrator
// may settle, and the members with their names.
func state(ctx context.Context, h *routes.HTTP, r *httpapp.Request, actor *cstore.User, projectID string) (any, error) {
	c := h.Ctx()
	_, projectRecord, err := project(h, r, actor, projectID, cstore.Viewer)
	if err != nil {
		return nil, err
	}
	role, err := c.Role(ctx, actor.ID, projectID)
	if err != nil {
		return nil, err
	}
	collections := map[string][]json.RawMessage{}
	for _, kind := range visibleKinds {
		rows, err := c.Store.List(ctx, store.Kind(kind), &projectID)
		if err != nil {
			return nil, err
		}
		collections[kind] = rows
	}
	members, err := c.Store.List(ctx, "memberships", &projectID)
	if err != nil {
		return nil, err
	}
	expert := false
	for _, raw := range members {
		var member cstore.Membership
		if err := cstore.Decode("memberships", raw, &member); err != nil {
			return nil, err
		}
		if member.UserID == actor.ID {
			expert = member.DomainExpert != nil && *member.DomainExpert
			break
		}
	}
	draftRaw, err := c.Store.Get(ctx, "factoryDrafts", profilehandler.FactoryDraftID(projectID))
	if err != nil {
		return nil, err
	}
	var draft any
	if draftRaw != nil {
		record, err := object(draftRaw)
		if err != nil {
			return nil, err
		}
		summary := jsjson.NewObject()
		for _, key := range []string{"revision", "digest", "submittedBy", "updatedAt"} {
			value, ok := record.Get(key)
			if !ok {
				value = jsjson.Undefined{}
			}
			summary.Set(key, value)
		}
		draft = summary
	}
	policies := make([]*automation.Policy, len(collections["policies"]))
	for i, raw := range collections["policies"] {
		var value cstore.Policy
		if err := cstore.Decode("policies", raw, &value); err != nil {
			return nil, err
		}
		record, err := object(raw)
		if err != nil {
			return nil, err
		}
		policies[i] = &automation.Policy{Value: &value, Object: record}
	}
	views, err := h.Services.Automation.Views(ctx, projectID, policies)
	if err != nil {
		return nil, err
	}
	operationRaws, err := c.Store.List(ctx, "operations", &projectID)
	if err != nil {
		return nil, err
	}
	operations := make([]*cstore.Operation, len(operationRaws))
	for i, raw := range operationRaws {
		var value cstore.Operation
		if err := cstore.Decode("operations", raw, &value); err != nil {
			return nil, err
		}
		operations[i] = &value
	}
	// The members' users are read at once; a member whose user is missing fails as reading it alone would.
	userIDs := make([]string, 0, len(members))
	for _, raw := range members {
		if member, err := object(raw); err == nil {
			userID, _ := member.String("userId")
			userIDs = append(userIDs, userID)
		}
	}
	users, err := c.Store.GetMany(ctx, "users", userIDs)
	if err != nil {
		return nil, err
	}
	named := make([]any, len(members))
	for i, raw := range members {
		member, err := object(raw)
		if err != nil {
			return nil, err
		}
		userID, _ := member.String("userId")
		userRaw, found := users[userID]
		if !found {
			return nil, domain.NewError(domain.NotFound)
		}
		user, err := object(userRaw)
		if err != nil {
			return nil, err
		}
		name, ok := user.Get("name")
		if !ok {
			name = jsjson.Undefined{}
		}
		named[i] = member.Clone().Set("name", name)
	}
	answer := jsjson.Obj("project", projectRecord, "role", string(role), "domainExpert", expert)
	for _, kind := range visibleKinds {
		rows, err := visibleRows(kind, collections[kind], role)
		if err != nil {
			return nil, err
		}
		answer.Set(kind, rows)
	}
	viewList := make([]any, len(views))
	for i, view := range views {
		viewList[i] = view
	}
	unsettled := append(deliveryhandler.UnsettledWrites(operations), deliveryhandler.UnsettledMerges(operations)...)
	writes := make([]any, len(unsettled))
	for i, write := range unsettled {
		writes[i] = write
	}
	answer.Set("factoryDraft", draft).Set("policies", viewList).Set("unsettledWrites", writes).Set("members", named)
	return answer, nil
}
