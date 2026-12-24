// Package ticketsroutes serves the tracker event routes: event connections, their polls and write-back. Tickets
// are taken in only by Milo's own authenticated reads; no route receives a provider's webhook delivery.
package ticketsroutes

import (
	"encoding/json"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Register serves the feature's routes on the application.
func Register(h *routes.HTTP) {
	s := h.Services
	h.Handle("POST", "/api/projects/:projectId/event-connections", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		connection, err := s.Intake.Create(r.Context(), actor, routes.ParamsOf(r).ProjectID, body)
		if err != nil {
			return nil, err
		}
		return routes.Raw(connection), nil
	})
	h.Handle("POST", "/api/projects/:projectId/event-connections/:id/poll", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		if h.Options.LongWork {
			return h.Defer(r, cstore.EventsPoll, p.ID, nil, nil)
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		if _, err := h.Ctx().Project(r.Context(), actor.ID, p.ProjectID, cstore.Admin); err != nil {
			return nil, err
		}
		stored, err := h.Ctx().Store.Require(r.Context(), "eventConnections", p.ID)
		if err != nil {
			return nil, err
		}
		var connection struct {
			ProjectID string `json:"projectId"`
		}
		if err := json.Unmarshal(stored, &connection); err != nil {
			return nil, err
		}
		if connection.ProjectID != p.ProjectID {
			return nil, domain.NewError(domain.NotFound)
		}
		count, err := s.Intake.Poll(r.Context(), actor, p.ID, 0, nil)
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("count", count), nil
	})
	// Ticket write-back is on by default; an administrator turns it off or on for one connection.
	h.Handle("POST", "/api/projects/:projectId/event-connections/:id/write-back", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("enabled", routes.Boolean()),
			routes.Field("revision", routes.PositiveInt()))
		if err != nil {
			return nil, err
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		enabled, _ := input.Get("enabled")
		revision, _ := input.Number("revision")
		connection, err := s.Intake.WriteBack(r.Context(), actor, p.ProjectID, p.ID, enabled.(bool), revision)
		if err != nil {
			return nil, err
		}
		return routes.Raw(connection), nil
	})
}
