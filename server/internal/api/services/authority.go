package services

import (
	"context"

	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// AuthorizeRuntime checks that an execution's scope still allows its work. Read-only assessment (no run)
// remains available while the project is paused, to a contributor; a run's execution requires an active
// project, the run's own performer, a run not asked to stop and, for a request's run, the request's owner and a
// request not cancelled, or else a project administrator. A disconnected project allows nothing (not_ready).
func AuthorizeRuntime(ctx context.Context, c *platform.Context, scope runtimeplatform.Scope) error {
	actor, err := c.User(ctx, scope.ActorID)
	if err != nil {
		return err
	}
	minimum := cstore.Contributor
	if scope.RunID != nil {
		minimum = cstore.Viewer
	}
	project, err := c.Project(ctx, actor.ID, scope.ProjectID, minimum)
	if err != nil {
		return err
	}
	if project.Status == cstore.Disconnected {
		return domain.NewError(domain.NotReady)
	}
	if scope.RunID == nil {
		return nil
	}
	if err := c.Active(project); err != nil {
		return err
	}
	raw, err := c.Store.Require(ctx, "runs", *scope.RunID)
	if err != nil {
		return err
	}
	var run cstore.RunsClass
	if err := cstore.Decode("runs", raw, &run); err != nil {
		return err
	}
	if run.ProjectID != project.ID || run.ActorID != actor.ID {
		return domain.NewError(domain.Forbidden)
	}
	if run.CancelRequested {
		return domain.NewError(domain.Cancelled)
	}
	if run.RequestID == nil {
		_, err := c.Project(ctx, actor.ID, scope.ProjectID, cstore.Admin)
		return err
	}
	raw, err = c.Store.Require(ctx, "requests", *run.RequestID)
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
	if request.State == cstore.WorkRequestStateCancelled {
		return domain.NewError(domain.Cancelled)
	}
	return nil
}
