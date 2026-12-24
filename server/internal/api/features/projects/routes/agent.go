package projectsroutes

import (
	"context"
	"encoding/json"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	"github.com/haandol/milo/server/internal/connectors/values"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// What the installation agent may do. The agent sets a factory up for a person who confirms each step in their
// own session, which Milo cannot see; so it holds no administrator authority as such, only these writes, each
// still checked against its current project role by the route itself:
//
//   - create a project with its source connection and required external CI;
//   - change that project's source connection and add its tracker connections;
//   - register the project's required external CI through a revision of the active profile that keeps every
//     name it requires and changes nothing else, and activate that revision;
//   - submit the factory-definition draft and start a baseline candidate;
//   - publish a reviewed baseline candidate as its initialization pull request, and adopt a baseline;
//   - activate the exact profile candidate Milo made from the definition merged on the default branch;
//   - make a person who has signed in to Milo an administrator.
//
// Every other write is refused before its route runs (access.Access.AgentScope), so nothing changes, and so are
// the reads the setup does not need.

func always(*httpapp.Request, *jsjson.Object) (bool, error) { return true, nil }

func allowAgent(h *routes.HTTP) {
	a := h.Access
	a.Allow("POST", "/api/projects", connectedProject(h))
	a.Allow("POST", "/api/projects/:projectId/reconnect", always)
	a.Allow("POST", "/api/projects/:projectId/event-connections", always)
	a.Allow("POST", "/api/projects/:projectId/profiles", requiredCIRevision(h))
	a.Allow("PUT", "/api/projects/:projectId/factory-draft", always)
	a.Allow("POST", "/api/projects/:projectId/runs", baselineRun)
	a.Allow("POST", "/api/projects/:projectId/baselines/:id/publish", always)
	a.Allow("POST", "/api/projects/:projectId/baselines/:id/adopt", always)
	a.Allow("POST", "/api/projects/:projectId/profiles/:id/activate", profileActivation(h))
	a.Allow("PUT", "/api/projects/:projectId/members/:id", adminAssignment(h))
}

// bodyObject is the request body when it is a JSON object (zod's z.record of strings to anything), nil
// otherwise; a body that is not JSON is invalid_input.
func bodyObject(r *httpapp.Request) (*jsjson.Object, error) {
	body, err := routes.Body(r)
	if err != nil {
		return nil, err
	}
	input, _ := body.(*jsjson.Object)
	return input, nil
}

func field(o *jsjson.Object, key string) any {
	value, ok := o.Get(key)
	if !ok {
		return jsjson.Undefined{}
	}
	return value
}

// webOrigin is a URL's origin as WHATWG URL reads it, false when it does not parse as a URL with a host.
func webOrigin(text string) (string, bool) {
	parsed, err := values.ParseWebURL(text)
	if err != nil {
		return "", false
	}
	return values.Origin(parsed), true
}

// sameRepository reports whether a stored connection and a requested one name the same repository at the same
// provider origin.
func sameRepository(connection cstore.SourceConnection, input *jsjson.Object) bool {
	provider, _ := field(input, "provider").(string)
	repository, isText := field(input, "repository").(string)
	if string(connection.Provider) != provider || !isText {
		return false
	}
	origin, isText := field(input, "origin").(string)
	if !isText {
		return false
	}
	requested, ok := webOrigin(origin)
	stored, storedOK := webOrigin(connection.Origin)
	if !ok || !storedOK || requested != stored {
		return false
	}
	if connection.Provider == cstore.ProviderGithub {
		return js.ToLowerCase(connection.Repository) == js.ToLowerCase(repository)
	}
	return connection.Repository == repository
}

// connectedProject admits a project whose settings come from its repository and Milo's verification, never
// from the agent's input. The agent never makes a second project for a repository Milo already connects: the
// setup reuses the one it administers, and a person's project, which the agent cannot see, is refused with
// conflict so the setup stops instead of duplicating it.
func connectedProject(h *routes.HTTP) func(r *httpapp.Request, _ *jsjson.Object) (bool, error) {
	return func(r *httpapp.Request, _ *jsjson.Object) (bool, error) {
		input, err := bodyObject(r)
		if err != nil || input == nil {
			return true, err
		}
		checks := field(input, "checks")
		_, undefined := checks.(jsjson.Undefined)
		list, isList := checks.([]any)
		own := (undefined || (isList && len(list) == 0)) && field(input, "ontologyEnabled") != false
		if !own {
			return false, nil
		}
		raws, err := h.Ctx().Store.List(r.Context(), "projects", nil)
		if err != nil {
			return false, err
		}
		for _, raw := range raws {
			var project cstore.Project
			if err := cstore.Decode("projects", raw, &project); err != nil {
				return false, err
			}
			if sameRepository(project.Connection, input) {
				return false, domain.NewError(domain.Conflict)
			}
		}
		return true, nil
	}
}

// settings is everything a profile applies except its required external CI.
func settings(profile *jsjson.Object) string {
	workflow := field(profile, "workflow")
	if _, undefined := workflow.(jsjson.Undefined); undefined {
		workflow = nil
	}
	return profiledomain.Canonical([]any{field(profile, "name"), field(profile, "checks"), field(profile, "limits"),
		field(profile, "stages"), field(profile, "harnessInstructions"), field(profile, "extensions"), workflow})
}

// keepsRequiredCI reports whether requiredCi keeps every name the active profile requires, so the agent
// registers required external CI and never removes or replaces any of it.
func keepsRequiredCI(requiredCI any, active *cstore.Profile) bool {
	names, ok := requiredCI.([]any)
	if !ok {
		return false
	}
	for _, name := range active.RequiredCi {
		found := false
		for _, item := range names {
			found = found || item == name
		}
		if !found {
			return false
		}
	}
	return true
}

func activeProfile(ctx context.Context, h *routes.HTTP, actor *cstore.User, projectID string) (*cstore.Profile, *jsjson.Object, error) {
	c := h.Ctx()
	project, err := c.Project(ctx, actor.ID, projectID, cstore.Admin)
	if err != nil {
		return nil, nil, err
	}
	raw, err := c.Store.Require(ctx, "profiles", project.ProfileID)
	if err != nil {
		return nil, nil, err
	}
	var active cstore.Profile
	if err := cstore.Decode("profiles", raw, &active); err != nil {
		return nil, nil, err
	}
	record, err := object(raw)
	return &active, record, err
}

func agentActor(user *jsjson.Object) (*cstore.User, error) {
	var actor cstore.User
	if err := cstore.Decode("users", jsjson.MustStringify(user), &actor); err != nil {
		return nil, domain.NewError(domain.InternalError)
	}
	return &actor, nil
}

// requiredCIRevision admits a revision of the active profile that only adds to its required external CI and
// changes nothing else.
func requiredCIRevision(h *routes.HTTP) func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
	return func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
		input, err := bodyObject(r)
		if err != nil || input == nil {
			return true, err
		}
		actor, err := agentActor(user)
		if err != nil {
			return false, err
		}
		active, record, err := activeProfile(r.Context(), h, actor, r.Param("projectId"))
		if err != nil {
			return false, err
		}
		return field(input, "parentId") == active.ID && settings(input) == settings(record) &&
			keepsRequiredCI(field(input, "requiredCi"), active), nil
	}
}

// baselineRun admits only a baseline candidate: requests and their code work belong to people.
func baselineRun(r *httpapp.Request, _ *jsjson.Object) (bool, error) {
	input, err := bodyObject(r)
	if err != nil || input == nil {
		return true, err
	}
	requestID := field(input, "requestId")
	_, undefined := requestID.(jsjson.Undefined)
	return field(input, "kind") == "baseline" && (undefined || requestID == nil), nil
}

// profileActivation admits the candidate Milo recorded for the definition on the project's default branch, or a
// revision of the active profile that differs from it only by adding required external CI.
func profileActivation(h *routes.HTTP) func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
	return func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
		ctx, c := r.Context(), h.Ctx()
		params := routes.ParamsOf(r)
		actor, err := agentActor(user)
		if err != nil {
			return false, err
		}
		if _, err := c.Project(ctx, actor.ID, params.ProjectID, cstore.Admin); err != nil {
			return false, err
		}
		raw, err := c.Store.Get(ctx, "profiles", params.ID)
		if err != nil {
			return false, err
		}
		if raw == nil {
			return true, nil
		}
		profile, err := object(raw)
		if err != nil {
			return false, err
		}
		if owner, _ := profile.String("projectId"); owner != params.ProjectID {
			return true, nil
		}
		recordRaw, err := c.Store.Get(ctx, "factoryDefinitions", profilehandler.FactoryDefinitionRecordID(params.ProjectID))
		if err != nil {
			return false, err
		}
		if recordRaw != nil {
			var record struct {
				ProjectID string  `json:"projectId"`
				Status    string  `json:"status"`
				ProfileID *string `json:"profileId"`
			}
			if err := json.Unmarshal(recordRaw, &record); err != nil {
				return false, err
			}
			source, _ := profile.Object("source")
			sourcePath := any(nil)
			if source != nil {
				sourcePath = field(source, "path")
			}
			if record.ProjectID == params.ProjectID && (record.Status == "proposed" || record.Status == "unchanged") &&
				record.ProfileID != nil && *record.ProfileID == params.ID && sourcePath == domain.FactoryPath {
				return true, nil
			}
		}
		active, activeRecord, err := activeProfile(ctx, h, actor, params.ProjectID)
		if err != nil {
			return false, err
		}
		template := func(o *jsjson.Object) bool { return field(o, "instructionsTemplate") == true }
		factory := func(o *jsjson.Object) string {
			value := field(o, "factory")
			if _, undefined := value.(jsjson.Undefined); undefined || value == nil {
				value = jsjson.NewObject()
			}
			return profiledomain.Canonical(value)
		}
		return field(profile, "parentId") == active.ID && settings(profile) == settings(activeRecord) &&
			keepsRequiredCI(field(profile, "requiredCi"), active) && template(profile) == template(activeRecord) &&
			factory(profile) == factory(activeRecord), nil
	}
}

// adminAssignment admits the administrator role only, and only for a person with a Milo user, which their first
// sign-in created.
func adminAssignment(h *routes.HTTP) func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
	return func(r *httpapp.Request, user *jsjson.Object) (bool, error) {
		body, err := routes.Body(r)
		if err != nil {
			return false, err
		}
		if _, err := routes.Parse(body, routes.Field("role", routes.Literal("admin"))); err != nil {
			return false, nil
		}
		raw, err := h.Ctx().Store.Get(r.Context(), store.Kind("users"), r.Param("id"))
		if err != nil || raw == nil {
			return false, err
		}
		var target cstore.User
		if err := cstore.Decode("users", raw, &target); err != nil {
			return false, err
		}
		self, _ := user.String("id")
		return target.ProjectID == "installation" && target.Enabled && (target.Agent == nil || !*target.Agent) &&
			target.ID != self, nil
	}
}
