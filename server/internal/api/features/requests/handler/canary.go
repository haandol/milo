package requestshandler

import (
	"context"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// CanaryKey is the logical key of the factory canary request of one UTC day in a project: one request per day,
// whoever administers the project when it is made.
func CanaryKey(projectID, day string) string { return platform.Hash(projectID + ":canary:" + day) }

// CreateCanary records the factory canary request of day in the project as the first revision of that day's
// logical request: a direct request with the given fixed title and body, its requester the actor, who needs
// current administrator access to the active project. It is analysed and worked through the same path as any
// direct request. It carries its day and deadline, running until judged. A call for a day that already has its
// request answers that request and records nothing (false).
func (r *Requests) CreateCanary(ctx context.Context, actor *cstore.User, projectID, day, title, body string, deadline float64) (Request, bool, error) {
	logicalKey := CanaryKey(projectID, day)
	var result Request
	created := false
	err := r.ctx.Write(ctx, actor.ID, projectID, "canary.created", logicalKey, func(ctx context.Context) error {
		created = false
		project, err := r.ctx.Project(ctx, actor.ID, projectID, cstore.Admin)
		if err != nil {
			return err
		}
		if err := r.ctx.Active(project); err != nil {
			return err
		}
		requests, err := listRecords[cstore.WorkRequest](ctx, r.ctx.Store, "requests", inProject(projectID))
		if err != nil {
			return err
		}
		if index := slices.IndexFunc(requests, func(item Request) bool { return item.Value.LogicalKey == logicalKey }); index >= 0 {
			result = requests[index]
			return nil
		}
		redact, err := r.ctx.Store.Redactor(ctx, projectID)
		if err != nil {
			return err
		}
		entity, err := r.ctx.Entity(projectID, "")
		if err != nil {
			return err
		}
		result, err = putRecord[cstore.WorkRequest](ctx, r.ctx.Store, "requests", entity.Object().
			Set("title", redact(title)).Set("body", redact(body)).Set("initiatorId", actor.ID).Set("assigneeId", nil).
			Set("logicalKey", logicalKey).Set("predecessorId", nil).
			Set("source", jsjson.Obj("provider", string(cstore.Direct), "objectId", logicalKey, "revision", "1", "url", nil)).
			Set("state", string(cstore.Received)).Set("analysis", nil).Set("decisionIds", []any{}).
			Set("canary", jsjson.Obj("day", day, "deadline", deadline, "outcome", string(cstore.WorkRequestCanaryOutcomeRunning),
				"judgedAt", nil, "cleanedAt", nil)), 0)
		created = err == nil
		return err
	})
	if err != nil {
		return Request{}, false, err
	}
	return result, created, nil
}

// EndWork ends a request together with the requests split or discovered from it, as a terminal ticket ends its
// work: each of them that has not ended is cancelled, its unfinished runs receive stop intent, and an ended one
// is left as it is. In the caller's transaction.
func EndWork(ctx context.Context, c *platform.Context, request *cstore.WorkRequest) error {
	requests, err := listRecords[cstore.WorkRequest](ctx, c.Store, "requests", inProject(request.ProjectID))
	if err != nil {
		return err
	}
	ending := map[string]bool{}
	for _, item := range requests {
		if item.Value.ID != request.ID && parentID(item.Value) != request.ID {
			continue
		}
		if !endedState(item.Value.State) {
			if _, err := putRecord[cstore.WorkRequest](ctx, c.Store, "requests",
				item.Object.Clone().Set("state", string(cstore.WorkRequestStateCancelled)).Set("hold", nil).Set("updatedAt", c.Now()),
				item.Value.Revision); err != nil {
				return err
			}
		}
		ending[item.Value.ID] = true
	}
	runs, err := listRecords[cstore.RunsClass](ctx, c.Store, "runs", inProject(request.ProjectID))
	if err != nil {
		return err
	}
	for _, run := range runs {
		if ending[text(run.Value.RequestID)] && !domain.RunEnded(run.Value.Status) {
			if _, err := putRecord[cstore.RunsClass](ctx, c.Store, "runs", CancellationRequested(run, c.Now()), run.Value.Revision); err != nil {
				return err
			}
		}
	}
	return nil
}
