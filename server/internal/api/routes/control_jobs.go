package routes

import (
	"context"
	"encoding/json"
	"slices"

	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// controlRule is the minimum standing a deferred action needs, checked before its intent is recorded (and by
// the worker again before it runs): the target's kind, the role (business_model is an administrator or a
// designated domain expert, who own business-model meaning) and whether a target revision is required.
type controlRule struct {
	kind     store.Kind
	access   string
	revision bool
}

var controlRules = map[cstore.ControlAction]controlRule{
	cstore.BaselineAdopt:   {"baselines", "admin", true},
	cstore.OntologyAdopt:   {"ontologies", "business_model", true},
	cstore.BaselinePublish: {"baselines", "admin", true},
	cstore.PullClassify:    {"pulls", "contributor", false},
	cstore.PolicyValidate:  {"policies", "contributor", true},
	cstore.PullMerge:       {"pulls", "admin", false},
	cstore.RunPublish:      {"runs", "contributor", false},
	cstore.EventsPoll:      {"eventConnections", "admin", false},
}

func authorizeControl(ctx context.Context, c *platform.Context, actor *cstore.User, projectID string,
	action cstore.ControlAction, targetID string, expected *int64) error {
	rule, ok := controlRules[action]
	if !ok {
		return Invalid()
	}
	if expected != nil && (*expected <= 0 || *expected > maxSafeInteger) {
		return Invalid()
	}
	if rule.revision && expected == nil {
		return Invalid()
	}
	var err error
	switch rule.access {
	case "business_model":
		_, err = c.BusinessModelOwner(ctx, actor.ID, projectID)
	default:
		_, err = c.Project(ctx, actor.ID, projectID, cstore.RoleEnum(rule.access))
	}
	if err != nil {
		return err
	}
	raw, err := c.Store.Require(ctx, rule.kind, targetID)
	if err != nil {
		return err
	}
	var target struct {
		ProjectID string  `json:"projectId"`
		Revision  float64 `json:"revision"`
		Provider  string  `json:"provider"`
		RequestID *string `json:"requestId"`
	}
	if err := json.Unmarshal(raw, &target); err != nil {
		return err
	}
	if target.ProjectID != projectID {
		return domain.NewError(domain.NotFound)
	}
	if action == cstore.EventsPoll && !(c.Events != nil && ticketsdomain.PolledTracker(c.Events, target.Provider)) {
		return domain.NewError(domain.NotReady)
	}
	if expected != nil && target.Revision != float64(*expected) {
		return domain.NewError(domain.Conflict)
	}
	if action == cstore.RunPublish && target.RequestID != nil {
		raw, err := c.Store.Require(ctx, "requests", *target.RequestID)
		if err != nil {
			return err
		}
		var request cstore.WorkRequest
		if err := cstore.Decode("requests", raw, &request); err != nil {
			return err
		}
		if _, err := c.OwnRequest(ctx, actor.ID, &request); err != nil {
			return err
		}
	}
	// Pause and connection rules belong to each service: validation and reconciliation can be allowed while paused.
	return nil
}

// Enqueue records, as the actor's audited control_job.queued action on the target, the intent to run a long
// action on a target of the project, after the action's standing is checked as the worker checks it again
// before it runs; the same actor's queued or running job of the same action, target, revision and examples is
// answered instead of a second one. It answers the job as stored. Only the worker runs it; this records intent.
func Enqueue(ctx context.Context, c *platform.Context, actor *cstore.User, projectID string, action cstore.ControlAction,
	targetID string, expected *int64, exampleIDs []string) (json.RawMessage, error) {
	if exampleIDs == nil {
		exampleIDs = []string{}
	}
	var expectedValue any
	if expected != nil {
		expectedValue = float64(*expected)
	}
	examples := make([]any, len(exampleIDs))
	for i, id := range exampleIDs {
		examples[i] = id
	}
	var job json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "control_job.queued", targetID, func(ctx context.Context) error {
		if err := authorizeControl(ctx, c, actor, projectID, action, targetID, expected); err != nil {
			return err
		}
		raws, err := c.Store.List(ctx, "controlJobs", &projectID)
		if err != nil {
			return err
		}
		for _, raw := range raws {
			var pending cstore.ControlJob
			if err := cstore.Decode("controlJobs", raw, &pending); err != nil {
				return err
			}
			sameRevision := (pending.ExpectedRevision == nil) == (expected == nil) &&
				(expected == nil || *pending.ExpectedRevision == float64(*expected))
			if pending.ActorID == actor.ID && pending.Action == action && pending.TargetID == targetID && sameRevision &&
				slices.Equal(pending.ExampleIDS, exampleIDs) &&
				(pending.State == cstore.ControlJobStateQueued || pending.State == cstore.ControlJobStateRunning) {
				job = raw
				return nil
			}
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		record := entity.Object()
		record.Set("action", string(action)).Set("targetId", targetID).Set("expectedRevision", expectedValue).
			Set("exampleIds", examples).Set("actorId", actor.ID).Set("state", "queued").Set("result", nil).
			Set("error", nil).Set("startedAt", nil).Set("completedAt", nil)
		body, err := jsjson.Stringify(record)
		if err != nil {
			return err
		}
		job, err = c.Store.Put(ctx, "controlJobs", body, 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return job, nil
}
