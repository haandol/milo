// Package reviewroutes serves the review automation routes: pull requests, examples, policies, evaluation cases and
// the review mode.
package reviewroutes

import (
	"encoding/json"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// answer is a record a service answers, as it is stored (null for none).
func answer[T any](record *deliveryhandler.Record[T], err error) (any, error) {
	if err != nil {
		return nil, err
	}
	if record == nil {
		return nil, nil
	}
	return record.Object, nil
}

// raw is a stored record a service answers.
func raw(record json.RawMessage, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return routes.Raw(record), nil
}

// Register serves the feature's routes on the application.
func Register(h *routes.HTTP) {
	s := h.Services
	h.Handle("POST", "/api/projects/:projectId/pulls/:id/refresh", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Delivery.Refresh(r.Context(), actor, p.ProjectID, p.ID))
	})
	h.Handle("POST", "/api/projects/:projectId/pulls/:id/classify", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		if _, err := h.Ctx().Project(r.Context(), actor.ID, p.ProjectID, cstore.Contributor); err != nil {
			return nil, err
		}
		if h.Options.LongWork {
			return h.Defer(r, cstore.PullClassify, p.ID, nil, nil)
		}
		return answer(s.Automation.Classify(r.Context(), actor, p.ProjectID, p.ID))
	})
	h.Handle("POST", "/api/projects/:projectId/pulls/:id/merge", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		if h.Options.LongWork {
			return h.Defer(r, cstore.PullMerge, p.ID, nil, nil)
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Merge(r.Context(), actor, p.ProjectID, p.ID))
	})
	h.Handle("POST", "/api/projects/:projectId/examples", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Mark(r.Context(), actor, routes.ParamsOf(r).ProjectID, body))
	})
	h.Handle("POST", "/api/projects/:projectId/policies", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Draft(r.Context(), actor, routes.ParamsOf(r).ProjectID, body))
	})
	h.Handle("POST", "/api/projects/:projectId/policies/:id/validate", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("revision", routes.PositiveInt()),
			routes.Field("exampleIds", routes.Array(routes.AnyString(), 1, -1)))
		if err != nil {
			return nil, err
		}
		number, _ := input.Number("revision")
		items, _ := input.Get("exampleIds")
		exampleIDs := []string{}
		for _, item := range items.([]any) {
			exampleIDs = append(exampleIDs, item.(string))
		}
		if h.Options.LongWork {
			revision := int64(number)
			return h.Defer(r, cstore.PolicyValidate, p.ID, &revision, exampleIDs)
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Validate(r.Context(), actor, p.ProjectID, p.ID, number, exampleIDs, nil))
	})
	h.Handle("POST", "/api/projects/:projectId/policies/:id/activate", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		revision, err := routes.Revision(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Activate(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
	})
	h.Handle("POST", "/api/projects/:projectId/evaluation-cases/:id/archive", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return raw(s.EvaluationCases.Archive(r.Context(), actor, p.ProjectID, p.ID, body))
	})
	h.Handle("POST", "/api/projects/:projectId/review-mode", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("revision", routes.PositiveInt()),
			routes.Field("mode", routes.Enum("manual", "display", "apply")))
		if err != nil {
			return nil, err
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		mode, _ := input.String("mode")
		revision, _ := input.Number("revision")
		return answer(s.Automation.SetReviewMode(r.Context(), actor, p.ProjectID, cstore.ProjectReviewMode(mode), revision))
	})
	// Solo operation is off until an administrator turns it on for the project.
	h.Handle("POST", "/api/projects/:projectId/solo-operation", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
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
		return answer(s.Automation.SetSoloOperation(r.Context(), actor, p.ProjectID, enabled.(bool), revision))
	})
	h.Handle("POST", "/api/projects/:projectId/pulls/:id/counterexamples", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Counterexample(r.Context(), actor, p.ProjectID, p.ID, body))
	})
	h.Handle("POST", "/api/projects/:projectId/pulls/:id/tier-floor", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Raise(r.Context(), actor, p.ProjectID, p.ID, body))
	})
	h.Handle("DELETE", "/api/projects/:projectId/pulls/:id/tier-floor", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return answer(s.Automation.Withdraw(r.Context(), actor, p.ProjectID, p.ID))
	})
	h.Handle("POST", "/api/projects/:projectId/policies/:id/pause", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		revision, err := routes.Revision(r)
		if err != nil {
			return nil, err
		}
		policy, err := s.Automation.Pause(r.Context(), actor, p.ProjectID, p.ID, float64(revision))
		if err != nil {
			return nil, err
		}
		// A paused rubric leaves every pull request high: the merges it queued stop.
		if err := s.Automation.StopQueued(r.Context(), actor, p.ProjectID, nil); err != nil {
			return nil, err
		}
		return answer(policy, nil)
	})
	h.Handle("POST", "/api/projects/:projectId/policies/:id/archive", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		reviewed, err := routes.Revision(r)
		if err != nil {
			return nil, err
		}
		// The revision is checked again inside the archive, so this status is the one it archives.
		stored, err := h.Ctx().Store.Get(r.Context(), "policies", p.ID)
		if err != nil {
			return nil, err
		}
		var before *struct {
			Revision float64 `json:"revision"`
			Status   string  `json:"status"`
		}
		if stored != nil {
			if err := json.Unmarshal(stored, &before); err != nil {
				return nil, err
			}
		}
		policy, err := s.Automation.Archive(r.Context(), actor, p.ProjectID, p.ID, float64(reviewed))
		if err != nil {
			return nil, err
		}
		// Archiving the active rubric leaves every pull request high, like a pause.
		if before != nil && before.Revision == float64(reviewed) && before.Status == "active" {
			if err := s.Automation.StopQueued(r.Context(), actor, p.ProjectID, nil); err != nil {
				return nil, err
			}
		}
		return answer(policy, nil)
	})
}
