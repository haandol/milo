// Package runsroutes serves the work routes: requests, runs, decisions, baselines and ontologies, settlements,
// publications, the factory loop, the dashboard and feedback. Each route reads its parameters, body and actor in
// the order the TypeScript route does, so a request that is refused for two reasons is refused for the same one.
package runsroutes

import (
	"encoding/json"

	factoryloophandler "github.com/haandol/milo/server/internal/api/features/factory-loop/handler"
	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// raw answers a stored record, or the service's failure.
func raw(value json.RawMessage, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return routes.Raw(value), nil
}

// object answers a JSON object, or the service's failure.
func object(value *jsjson.Object, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	return value, nil
}

// actorAnd runs work with the request's parameters and actor, authenticated first.
func actorAnd(h *routes.HTTP, work func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error)) httpapp.Handler {
	return func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		return work(r, p, actor)
	}
}

// actorBody runs work with the request's parameters, actor and JSON body, in that order.
func actorBody(h *routes.HTTP, work func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error)) httpapp.Handler {
	return actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		return work(r, p, actor, body)
	})
}

// actorRevision runs work with the request's parameters, actor and body revision, in that order.
func actorRevision(h *routes.HTTP, work func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error)) httpapp.Handler {
	return actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		revision, err := routes.Revision(r)
		if err != nil {
			return nil, err
		}
		return work(r, p, actor, revision)
	})
}

// loopDefinitions is the factory loop definitions service the factory definitions observe beside their own.
func loopDefinitions(h *routes.HTTP) *factoryloophandler.FactoryLoopDefinitions {
	if loop, ok := h.Services.FactoryDefinitions.FactoryLoop.(*factoryloophandler.FactoryLoopDefinitions); ok {
		return loop
	}
	return factoryloophandler.NewFactoryLoopDefinitions(h.Ctx())
}

var taskKinds = []string{"baseline", "ontology", "analysis", "decision", "change"}

// Register serves the work and feedback routes on the application.
func Register(h *routes.HTTP) {
	registerWork(h)
	registerFactoryLoop(h)
	registerFeedback(h)
}

func registerWork(h *routes.HTTP) {
	s := h.Services
	h.Handle("POST", "/api/projects/:projectId/requests", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		var key *string
		if value, ok := r.HeaderValue("idempotency-key"); ok {
			key = &value
		}
		request, err := s.Requests.Create(r.Context(), actor, p.ProjectID, body, key)
		if err != nil {
			return nil, err
		}
		return request.Object, nil
	}))
	h.Handle("POST", "/api/projects/:projectId/runs", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		body, err := routes.Body(r)
		if err != nil {
			return nil, err
		}
		input, err := routes.Parse(body,
			routes.Field("kind", routes.Enum(taskKinds...)),
			routes.Field("requestId", routes.Default(routes.Nullable(routes.AnyString()), func() any { return nil })))
		if err != nil {
			return nil, err
		}
		actor, err := h.Actor(r)
		if err != nil {
			return nil, err
		}
		kind, _ := input.String("kind")
		var requestID *string
		if id, ok := input.String("requestId"); ok {
			requestID = &id
		}
		return raw(s.Runs.Enqueue(r.Context(), actor, p.ProjectID, cstore.TaskKind(kind), requestID, runsEnqueueOptions()))
	})
	h.Handle("POST", "/api/projects/:projectId/runs/:id/cancel", actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
		return raw(s.Runs.Cancel(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
	}))
	// An administrator compares a merged batch again, or works it again without the points left out.
	h.Handle("POST", "/api/projects/:projectId/runs/:id/improvement/recompare", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Improvements.Recompare(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	// An administrator ends a batch nothing presents or decides any more, with a reason.
	h.Handle("POST", "/api/projects/:projectId/runs/:id/improvement/end", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Improvements.End(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	// What a member may do with an improvement batch now, as the server decides each request.
	h.Handle("GET", "/api/projects/:projectId/runs/:id/improvement/actions", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		actions, err := s.Improvements.Actions(r.Context(), actor, p.ProjectID, p.ID)
		if err != nil {
			return nil, err
		}
		return actions.Object(), nil
	}))
	// Preview screens of a run's latest round, for project members; the images never leave Milo otherwise.
	h.Handle("GET", "/api/projects/:projectId/runs/:id/screens", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return screens(r, h, p, actor)
	}))
	// The UI test report of a run's latest evaluation, and one of its captures, for project members; neither
	// leaves Milo otherwise.
	h.Handle("GET", "/api/projects/:projectId/runs/:id/ui-tests", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return uiTestReport(r, h, p, actor)
	}))
	h.Handle("GET", "/api/projects/:projectId/runs/:id/ui-tests/screens/:screenId", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return uiTestScreen(r, h, p, actor)
	}))
	// Read-only views: the canvas from canonical state, the header values from CloudWatch.
	h.Handle("GET", "/api/projects/:projectId/dashboard", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return object(s.Dashboard.View(r.Context(), actor, p.ProjectID))
	}))
	// The execution snapshot alone: running and retrying work, holds, tokens, run time and rate limits.
	h.Handle("GET", "/api/projects/:projectId/dashboard/state", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return object(s.Dashboard.State(r.Context(), actor, p.ProjectID))
	}))
	h.Handle("GET", "/api/projects/:projectId/dashboard/metrics", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return object(s.Dashboard.Metrics(r.Context(), actor, p.ProjectID))
	}))
	settlement := []routes.FieldRule{
		routes.Field("revision", routes.PositiveInt()),
		routes.Field("reason", routes.Trimmed(1, 2000)),
	}
	// An administrator settles, after checking the provider, an outcome that reads could not establish: the end
	// of work (runs), or a write (operations) as not applied, as applied with no commit of its own identified, or,
	// for a publication a person rewrote, as rewritten. Milo reads once more first.
	h.Handle("POST", "/api/projects/:projectId/runs/:id/settle", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		input, err := routes.Parse(body, settlement...)
		if err != nil {
			return nil, err
		}
		revision, _ := input.Number("revision")
		reason, _ := input.String("reason")
		return raw(s.Runs.SettleEnd(r.Context(), actor, p.ProjectID, p.ID, runsSettlement(revision, reason)))
	}))
	writeSettlement := append(append([]routes.FieldRule{}, settlement...),
		routes.Field("outcome", routes.Optional(routes.Enum("not_applied", "rewritten", "unidentified"))))
	h.Handle("POST", "/api/projects/:projectId/operations/:id/settle", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		input, err := routes.Parse(body, writeSettlement...)
		if err != nil {
			return nil, err
		}
		revision, _ := input.Number("revision")
		reason, _ := input.String("reason")
		outcome, _ := input.String("outcome")
		operation, err := s.Delivery.SettleWrite(r.Context(), actor, p.ProjectID, p.ID, writeSettlementInput(revision, reason, outcome))
		if err != nil {
			return nil, err
		}
		return operation.Object, nil
	}))
	h.Handle("POST", "/api/projects/:projectId/runs/:id/resume", actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
		return raw(s.Runs.Resume(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
	}))
	h.Handle("POST", "/api/projects/:projectId/baselines/:id/adopt", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		if h.Options.LongWork {
			return deferRevision(h, r, cstore.BaselineAdopt, p.ID)
		}
		return actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
			return raw(s.Baselines.Adopt(r.Context(), actor, p.ProjectID, p.ID, revision))
		})(r, nil)
	})
	h.Handle("POST", "/api/projects/:projectId/baselines/:id/publish", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		if h.Options.LongWork {
			return deferRevision(h, r, cstore.BaselinePublish, p.ID)
		}
		return actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
			return pullAnswer(s.Delivery.PublishBaseline(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
		})(r, nil)
	})
	h.Handle("POST", "/api/projects/:projectId/ontologies/:id/adopt", func(r *httpapp.Request, _ *httpapp.Response) (any, error) {
		p := routes.ParamsOf(r)
		if h.Options.LongWork {
			return deferRevision(h, r, cstore.OntologyAdopt, p.ID)
		}
		return actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
			return raw(s.Baselines.AdoptOntology(r.Context(), actor, p.ProjectID, p.ID, revision, profilehandler.OntologyAdopted))
		})(r, nil)
	})
	h.Handle("POST", "/api/projects/:projectId/requests/:id/answer", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		request, err := s.Requests.Answer(r.Context(), actor, p.ProjectID, p.ID, body)
		if err != nil {
			return nil, err
		}
		return request.Object, nil
	}))
	h.Handle("POST", "/api/projects/:projectId/decisions/:id/review", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		decision, err := s.Requests.ReviewDecision(r.Context(), actor, p.ProjectID, p.ID, body)
		if err != nil {
			return nil, err
		}
		return decision.Object, nil
	}))
	h.Handle("POST", "/api/projects/:projectId/decisions/review", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		decisions, err := s.Requests.ReviewDecisions(r.Context(), actor, p.ProjectID, body)
		if err != nil {
			return nil, err
		}
		out := make([]any, len(decisions))
		for i, decision := range decisions {
			out[i] = decision.Object
		}
		return out, nil
	}))
	h.Handle("PUT", "/api/projects/:projectId/decisions/:id", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		decision, err := s.Requests.ReviseDecision(r.Context(), actor, p.ProjectID, p.ID, body)
		if err != nil {
			return nil, err
		}
		return decision.Object, nil
	}))
	h.Handle("POST", "/api/projects/:projectId/runs/:id/publish", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		return publishRun(h, r, p, actor)
	}))
}

// deferRevision defers a long action on the target at the body's revision, which is read first.
func deferRevision(h *routes.HTTP, r *httpapp.Request, action cstore.ControlAction, targetID string) (any, error) {
	revision, err := routes.Revision(r)
	if err != nil {
		return nil, err
	}
	return h.Defer(r, action, targetID, &revision, nil)
}

func registerFactoryLoop(h *routes.HTTP) {
	s := h.Services
	h.Handle("GET", "/api/projects/:projectId/patterns", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		groups, err := s.Evolutions.Patterns(r.Context(), actor, p.ProjectID)
		if err != nil {
			return nil, err
		}
		patterns := make([]any, len(groups))
		for i, group := range groups {
			patterns[i] = group.Object()
		}
		return jsjson.Obj("patterns", patterns), nil
	}))
	h.Handle("GET", "/api/projects/:projectId/pattern-periods", actorAnd(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
		periods, err := s.PatternPeriods.List(r.Context(), actor, p.ProjectID)
		if err != nil {
			return nil, err
		}
		return jsjson.Obj("periods", routes.Raws(periods)), nil
	}))
	// An administrator activates the exact factory loop definition .milo/factory/MILO.md yielded.
	h.Handle("POST", "/api/projects/:projectId/factory-loop-definitions/:id/activate", actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
		return raw(loopDefinitions(h).Activate(r.Context(), actor, p.ProjectID, p.ID, revision))
	}))
	// An administrator's immediate pattern review is a period of its own, evaluated like a scheduled one.
	h.Handle("POST", "/api/projects/:projectId/patterns", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.PatternPeriods.Start(r.Context(), actor, p.ProjectID, body))
	}))
	h.Handle("POST", "/api/projects/:projectId/reviews/:id/run", actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
		return raw(s.Evolutions.RequestReview(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
	}))
	h.Handle("POST", "/api/projects/:projectId/reviews/:id/candidates", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Evolutions.Generate(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	h.Handle("POST", "/api/projects/:projectId/reviews/:id/evolutions", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Evolutions.Prepare(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	h.Handle("POST", "/api/projects/:projectId/evolutions/:id/confirm", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Evolutions.Confirm(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	h.Handle("POST", "/api/projects/:projectId/evolutions/:id/activate", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Evolutions.Activate(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
	h.Handle("POST", "/api/projects/:projectId/evolutions/:id/reject", actorRevision(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, revision int64) (any, error) {
		return raw(s.Evolutions.Reject(r.Context(), actor, p.ProjectID, p.ID, float64(revision)))
	}))
	h.Handle("POST", "/api/projects/:projectId/evolutions/:id/rework", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		return raw(s.Evolutions.Rework(r.Context(), actor, p.ProjectID, p.ID, body))
	}))
}

func registerFeedback(h *routes.HTTP) {
	h.Handle("POST", "/api/projects/:projectId/feedback", actorBody(h, func(r *httpapp.Request, p routes.Params, actor *cstore.User, body any) (any, error) {
		input, err := routes.Parse(body,
			routes.Field("targetType", routes.Enum("run", "pull", "policy", "request")),
			routes.Field("targetId", routes.AnyString()),
			routes.Field("body", routes.String(1, 100000)))
		if err != nil {
			return nil, err
		}
		return raw(h.Services.Projects.Feedback(r.Context(), actor, p.ProjectID, feedbackInput(input)))
	}))
}
