package runsroutes

import (
	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	projectshandler "github.com/haandol/milo/server/internal/api/features/projects/handler"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/api/routes"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

func runsEnqueueOptions() runshandler.EnqueueOptions { return runshandler.EnqueueOptions{} }

func runsSettlement(revision float64, reason string) runshandler.Settlement {
	return runshandler.Settlement{Revision: revision, Reason: reason}
}

func writeSettlementInput(revision float64, reason, outcome string) deliveryhandler.SettleWriteInput {
	return deliveryhandler.SettleWriteInput{Revision: revision, Reason: reason, Outcome: cstore.WriteSettlementOutcome(outcome)}
}

func feedbackInput(input *jsjson.Object) projectshandler.FeedbackInput {
	targetType, _ := input.String("targetType")
	targetID, _ := input.String("targetId")
	body, _ := input.String("body")
	return projectshandler.FeedbackInput{TargetType: targetType, TargetID: targetID, Body: body}
}

// record reads a stored record as a JSON object in its stored key order.
func record(h *routes.HTTP, r *httpapp.Request, kind, id string) (*jsjson.Object, error) {
	raw, err := h.Ctx().Store.Require(r.Context(), store.Kind(kind), id)
	if err != nil {
		return nil, err
	}
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

// runOf is the project's run id: one of another project is not_found.
func runOf(h *routes.HTTP, r *httpapp.Request, p routes.Params) (*jsjson.Object, error) {
	run, err := record(h, r, "runs", p.ID)
	if err != nil {
		return nil, err
	}
	if projectID, _ := run.String("projectId"); projectID != p.ProjectID {
		return nil, domain.NewError(domain.NotFound)
	}
	return run, nil
}

// screens are the run's preview screens, each with its image when the stored screen is this run's.
func screens(r *httpapp.Request, h *routes.HTTP, p routes.Params, actor *cstore.User) (any, error) {
	if _, err := h.Ctx().Project(r.Context(), actor.ID, p.ProjectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := runOf(h, r, p)
	if err != nil {
		return nil, err
	}
	runID, _ := run.String("id")
	out := []any{}
	listed, _ := run.Get("screens")
	items, _ := listed.([]any)
	for _, item := range items {
		screen, ok := item.(*jsjson.Object)
		if !ok {
			continue
		}
		var png any
		if id, ok := screen.Get("screenId"); ok && jsjson.Truthy(id) {
			text, _ := id.(string)
			raw, err := h.Ctx().Store.Get(r.Context(), "screens", text)
			if err != nil {
				return nil, err
			}
			if raw != nil {
				value, _ := jsjson.ParseBytes(raw)
				if stored, ok := value.(*jsjson.Object); ok {
					if owner, _ := stored.String("runId"); owner == runID {
						png, _ = stored.Get("png")
					}
				}
			}
		}
		out = append(out, screen.Clone().Set("png", png))
	}
	return jsjson.Obj("screens", out), nil
}

// storedObject is the record of kind with the id as a JSON object, nil when there is none.
func storedObject(h *routes.HTTP, r *httpapp.Request, kind store.Kind, id string) (*jsjson.Object, error) {
	raw, err := h.Ctx().Store.Get(r.Context(), kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

// uiTestReport is the UI test report the run shows, its latest evaluation's (see Run.uiTestReport), with its
// steps and the ids of its captures but no image; null when the run shows none or the record is not that
// evaluation's.
func uiTestReport(r *httpapp.Request, h *routes.HTTP, p routes.Params, actor *cstore.User) (any, error) {
	if _, err := h.Ctx().Project(r.Context(), actor.ID, p.ProjectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := runOf(h, r, p)
	if err != nil {
		return nil, err
	}
	summary, _ := run.Object("uiTestReport")
	if summary == nil {
		return jsjson.Obj("report", nil), nil
	}
	id, _ := summary.String("reportId")
	stored, err := storedObject(h, r, "uiTestReports", id)
	if err != nil || stored == nil {
		return jsjson.Obj("report", nil), err
	}
	runID, _ := run.String("id")
	owner, _ := stored.String("runId")
	round, _ := summary.Number("round")
	judged, _ := stored.Number("round")
	if owner != runID || judged != round {
		return jsjson.Obj("report", nil), nil
	}
	return jsjson.Obj("report", stored), nil
}

// uiTestScreen is one UI test capture of the run with its image; the image is null unless the stored screen is a
// UI test capture of this run.
func uiTestScreen(r *httpapp.Request, h *routes.HTTP, p routes.Params, actor *cstore.User) (any, error) {
	if _, err := h.Ctx().Project(r.Context(), actor.ID, p.ProjectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := runOf(h, r, p)
	if err != nil {
		return nil, err
	}
	screenID := r.Param("screenId")
	var png any
	stored, err := storedObject(h, r, "screens", screenID)
	if err != nil {
		return nil, err
	}
	if stored != nil {
		runID, _ := run.String("id")
		owner, _ := stored.String("runId")
		reportID, _ := stored.String("uiReportId")
		if owner == runID && reportID != "" {
			png, _ = stored.Get("png")
		}
	}
	return jsjson.Obj("screenId", screenID, "png", png), nil
}

// publishRun publishes a run's change after the authority its work needs: the request's owner for a request's
// run, a project administrator otherwise; with long work, the publication is deferred.
func publishRun(h *routes.HTTP, r *httpapp.Request, p routes.Params, actor *cstore.User) (any, error) {
	c := h.Ctx()
	if _, err := c.Project(r.Context(), actor.ID, p.ProjectID, cstore.Viewer); err != nil {
		return nil, err
	}
	run, err := runOf(h, r, p)
	if err != nil {
		return nil, err
	}
	if requestID, _ := run.Get("requestId"); jsjson.Truthy(requestID) {
		text, _ := requestID.(string)
		raw, err := c.Store.Require(r.Context(), "requests", text)
		if err != nil {
			return nil, err
		}
		var request cstore.WorkRequest
		if err := cstore.Decode("requests", raw, &request); err != nil {
			return nil, err
		}
		if _, err := c.OwnRequest(r.Context(), actor.ID, &request); err != nil {
			return nil, err
		}
	} else if _, err := c.Project(r.Context(), actor.ID, p.ProjectID, cstore.Admin); err != nil {
		return nil, err
	}
	if h.Options.LongWork {
		return h.Defer(r, cstore.RunPublish, p.ID, nil, nil)
	}
	return pullAnswer(h.Services.Delivery.PublishRun(r.Context(), actor, p.ProjectID, p.ID))
}

// pullAnswer answers a pull request as stored, or the service's failure.
func pullAnswer(pull *deliveryhandler.Pull, err error) (any, error) {
	if err != nil {
		return nil, err
	}
	if pull == nil {
		return nil, nil
	}
	return pull.Object, nil
}
