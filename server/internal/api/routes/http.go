// Package routes is what every feature's HTTP routes share: the composed services, the request's actor, its JSON
// body, path parameters and revision, and the deferral of long work to a control job. A feature's routes live in
// its own package (features/<feature>/routes) and register on the application through an HTTP value; the
// application package composes them all.
package routes

import (
	"encoding/json"

	"github.com/haandol/milo/server/internal/api/access"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/platform"
	"github.com/haandol/milo/server/internal/api/services"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Options are what the application's routes are told about how they serve.
type Options struct {
	// LongWork defers the long remote and model operations (baseline and ontology adoption, baseline and run
	// publication, pull classification and merge, rubric validation and tracker polls) to control jobs the
	// worker runs: the route records the intent and answers {"deferred":true,"jobId":...}. The production API
	// defers; without it the route runs the operation itself.
	LongWork bool
}

// HTTP is what a feature's routes register with and call: the application, request authentication and the
// agent's allowlist, the composed services and the serving options.
type HTTP struct {
	App      *httpapp.App
	Access   *access.Access
	Services *services.Services
	Options  Options
}

// Ctx is the services' platform context.
func (h *HTTP) Ctx() *platform.Context { return h.Services.Ctx }

// Handle registers a route on the application.
func (h *HTTP) Handle(method, pattern string, handler httpapp.Handler) {
	h.App.Handle(method, pattern, handler)
}

// Actor is the request's user, authenticated as access.Access.Actor does (a person by session cookie or bearer
// token, the installation agent by its ID token alone), as its record type.
func (h *HTTP) Actor(r *httpapp.Request) (*cstore.User, error) {
	object, err := h.Access.Actor(r)
	if err != nil {
		return nil, err
	}
	raw, err := jsjson.Stringify(object)
	if err != nil {
		return nil, err
	}
	var user cstore.User
	if err := cstore.Decode("users", raw, &user); err != nil {
		return nil, domain.NewError(domain.InternalError)
	}
	return &user, nil
}

// Body is the request body as the TypeScript routes read it: a text body parsed with JSON.parse (a text it
// refuses is invalid_input), and jsjson.Undefined without a body.
func Body(r *httpapp.Request) (any, error) { return r.JSONBody() }

// Params are the route's projectId and id path parameters ("" when the route has none).
type Params struct {
	ProjectID string
	ID        string
}

// ParamsOf reads the request's projectId and id path parameters.
func ParamsOf(r *httpapp.Request) Params {
	return Params{ProjectID: r.Param("projectId"), ID: r.Param("id")}
}

// Revision is the record revision a request body names, {"revision": n} with nothing else and n a positive
// safe integer; any other body is invalid_input.
func Revision(r *httpapp.Request) (int64, error) {
	body, err := Body(r)
	if err != nil {
		return 0, err
	}
	parsed, err := Parse(body, Field("revision", PositiveInt()))
	if err != nil {
		return 0, err
	}
	value, _ := parsed.Number("revision")
	return int64(value), nil
}

// Defer records the actor's intent to run a long action on the target of the request's project as a control
// job (see Enqueue) and answers the deferral: {"deferred":true,"jobId":id}.
func (h *HTTP) Defer(r *httpapp.Request, action cstore.ControlAction, targetID string, expected *int64,
	exampleIDs []string) (any, error) {
	params := ParamsOf(r)
	actor, err := h.Actor(r)
	if err != nil {
		return nil, err
	}
	job, err := Enqueue(r.Context(), h.Ctx(), actor, params.ProjectID, action, targetID, expected, exampleIDs)
	if err != nil {
		return nil, err
	}
	var queued struct {
		ID string `json:"id"`
	}
	if err := json.Unmarshal(job, &queued); err != nil {
		return nil, err
	}
	return jsjson.Obj("deferred", true, "jobId", queued.ID), nil
}

// ProjectCheck is the application's response check: an answer below 400 to a request of a route with a
// projectId parameter is sent only while the actor can still read that project, so a request that took the
// actor's own access away answers as the access check refuses it.
func (h *HTTP) ProjectCheck(r *httpapp.Request) error {
	projectID, ok := r.LookupParam("projectId")
	if !ok {
		return nil
	}
	actor, err := h.Actor(r)
	if err != nil {
		return err
	}
	_, err = h.Ctx().Project(r.Context(), actor.ID, projectID, cstore.Viewer)
	return err
}

// Raw is a stored record as an answer, written again as JSON.stringify would write the parsed record.
func Raw(raw json.RawMessage) any { return raw }

// Raws are stored records as an answer list.
func Raws(raws []json.RawMessage) []any {
	out := make([]any, len(raws))
	for i, raw := range raws {
		out[i] = raw
	}
	return out
}
