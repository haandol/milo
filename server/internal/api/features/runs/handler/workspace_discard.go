package runshandler

import (
	"context"
	"encoding/json"
	"errors"
	"slices"

	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// discardAttempts is how many removals that could not be confirmed are tried in all.
const discardAttempts = 3

// storedRun is a run as read: its contract fields and its record in stored key order.
type storedRun struct {
	*cstore.RunsClass
	record *jsjson.Object
}

func codeOf(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func decode[T any](kind store.Kind, raw json.RawMessage) (*T, error) {
	var value T
	if err := cstore.Decode(string(kind), raw, &value); err != nil {
		return nil, err
	}
	return &value, nil
}

func record(raw json.RawMessage) (*jsjson.Object, error) {
	value, err := jsjson.ParseBytes(raw)
	object, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

func list[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID *string) ([]*T, error) {
	raws, err := c.Store.List(ctx, kind, projectID)
	if err != nil {
		return nil, err
	}
	values := make([]*T, len(raws))
	for i, raw := range raws {
		if values[i], err = decode[T](kind, raw); err != nil {
			return nil, err
		}
	}
	return values, nil
}

// DiscardEndedWorkspaces removes the cached workspace of every request that ended — merged, closed, cancelled
// or finally failed — and whose rounds used one, once no work of the request may still use it. The removal runs
// the latest code work's adopted `before_remove` hook first, with the language tools the workspace was made
// with. A removal that cannot be confirmed is tried again in a later pass, at most three times in all; one the
// runner refuses as not ready (no free runtime session, or the runtime not ready) waits for a later pass
// without counting. Each attempt is recorded on the request with the hook's result, redacted and truncated.
// A reopened ticket becomes a new request and session, so the cache is never reused either way; a reopened pull
// request continues the same request, so work that used a cache after the recorded removal starts its removal
// over. Without a runner that removes workspaces nothing happens.
func DiscardEndedWorkspaces(ctx context.Context, c *platform.Context) error {
	discarder, ok := c.Runner.(runtimeplatform.WorkspaceDiscarder)
	if !ok {
		return nil
	}
	projects, err := list[cstore.Project](ctx, c, "projects", nil)
	if err != nil {
		return err
	}
	for _, project := range projects {
		raws, err := c.Store.List(ctx, "runs", &project.ID)
		if err != nil {
			return err
		}
		projectRuns := make([]storedRun, len(raws))
		byRequest := map[string][]storedRun{}
		for i, raw := range raws {
			run, err := decode[cstore.RunsClass]("runs", raw)
			if err != nil {
				return err
			}
			object, err := record(raw)
			if err != nil {
				return err
			}
			projectRuns[i] = storedRun{run, object}
			if run.RequestID != nil && *run.RequestID != "" {
				byRequest[*run.RequestID] = append(byRequest[*run.RequestID], projectRuns[i])
			}
		}
		// Pull requests are read only for a request whose own state does not already say it ended.
		var pulls []*cstore.PullsClass
		projectPulls := func() ([]*cstore.PullsClass, error) {
			if pulls == nil {
				listed, err := list[cstore.PullsClass](ctx, c, "pulls", &project.ID)
				if err != nil {
					return nil, err
				}
				pulls = listed
			}
			return pulls, nil
		}
		requests, err := list[cstore.WorkRequest](ctx, c, "requests", &project.ID)
		if err != nil {
			return err
		}
		for _, request := range requests {
			own := byRequest[request.ID]
			marker, tried := request.WorkspaceDiscard.Get()
			if tried && cachedSince(own, marker.At) {
				tried = false
			}
			if tried && (marker.Discarded != nil || marker.Attempts >= discardAttempts) {
				continue
			}
			if !cached(own) || slices.ContainsFunc(own, func(run storedRun) bool { return slices.Contains(ActiveStatuses, run.Status) }) {
				continue
			}
			done, err := ended(c, request, own, projectRuns, projectPulls)
			if err != nil {
				return err
			}
			if !done {
				continue
			}
			result, err := discarder.DiscardWorkspace(ctx, runtimeplatform.WorkspaceOwner{ProjectID: project.ID, RequestID: request.ID},
				removalHook(latestChange(own)))
			if errors.Is(err, errors.ErrUnsupported) {
				return nil
			}
			if codeOf(err) == domain.NotReady {
				continue
			}
			// Otherwise a failure is not confirmed; a later pass tries again within the attempts.
			var discarded any
			var stored *cstore.HookResult
			if err == nil && result != nil {
				discarded = result.Discarded
				// The hook's output is repository output, kept only redacted and truncated.
				if stored, err = StoredHook(ctx, c.Store, project.ID, result.Hook); err != nil {
					return err
				}
			}
			err = c.Store.Atomic(ctx, func(ctx context.Context) error {
				raw, err := c.Store.Require(ctx, "requests", request.ID)
				if err != nil {
					return err
				}
				current, err := decode[cstore.WorkRequest]("requests", raw)
				if err != nil {
					return err
				}
				object, err := record(raw)
				if err != nil {
					return err
				}
				attempts := 0.0
				if marker, ok := current.WorkspaceDiscard.Get(); ok && tried {
					attempts = marker.Attempts
				}
				object = object.Clone().Set("workspaceDiscard",
					jsjson.Obj("attempts", attempts+1, "at", c.Now(), "discarded", discarded, "hook", HookRecord(stored)))
				_, err = c.Store.Put(ctx, "requests", jsjson.MustStringify(object), int64(current.Revision))
				return err
			})
			if err != nil {
				return err
			}
		}
	}
	return nil
}

// removalHook is the `before_remove` hook the run's adopted profile names, with its timeout and the language
// tools the workspace was made with; null when it names none.
func removalHook(latest *storedRun) any {
	if latest == nil || latest.Profile.Factory == nil || latest.Profile.Factory.Hooks == nil {
		return nil
	}
	hooks := latest.Profile.Factory.Hooks
	if hooks.BeforeRemove == nil || *hooks.BeforeRemove == "" {
		return nil
	}
	timeout := float64(domain.FactoryHookTimeoutMS.Default)
	if hooks.TimeoutMS != nil {
		timeout = *hooks.TimeoutMS
	}
	hook := jsjson.Obj("script", *hooks.BeforeRemove, "timeoutMs", timeout)
	profile, _ := latest.record.Object("profile")
	factory, _ := profile.Object("factory")
	if tools, ok := factory.Object("tools"); ok {
		hook.Set("tools", tools)
	}
	return hook
}

// latestChange is the request's newest code work, the first of those created last; nil for none.
func latestChange(runs []storedRun) *storedRun {
	var latest *storedRun
	for i := range runs {
		if runs[i].Kind == cstore.RunKindChange && (latest == nil || runs[i].CreatedAt > latest.CreatedAt) {
			latest = &runs[i]
		}
	}
	return latest
}

// cached reports whether any round of the request worked in a cached workspace.
func cached(runs []storedRun) bool {
	for _, run := range runs {
		for _, attempt := range run.Attempts {
			if attempt.Workspace != nil && attempt.Workspace.State != cstore.Off {
				return true
			}
		}
	}
	return false
}

// cachedSince reports whether the request's work in a cached workspace went on after at.
func cachedSince(runs []storedRun, at float64) bool {
	return slices.ContainsFunc(runs, func(run storedRun) bool { return run.UpdatedAt > at && cached([]storedRun{run}) })
}

// ended reports whether the request ended: cancelled or done, its pull request merged or closed, or its latest
// code work failed with an allowance — rounds or active time — that leaves nothing to resume it with.
func ended(c *platform.Context, request *cstore.WorkRequest, runs, projectRuns []storedRun,
	pulls func() ([]*cstore.PullsClass, error)) (bool, error) {
	switch request.State {
	case cstore.WorkRequestStateCancelled, cstore.WorkRequestStateNoChange, cstore.WorkRequestStateDone:
		return true, nil
	}
	if latest := latestChange(runs); latest != nil && latest.Status == cstore.RunStatusFailed {
		if latest.Stage == "budget_exhausted" {
			return true, nil
		}
		members := make([]*cstore.RunsClass, len(projectRuns))
		for i := range projectRuns {
			members[i] = projectRuns[i].RunsClass
		}
		// Usage that is not on record ends nothing.
		if used, err := budget.AllowanceUsedUp(members, latest.RunsClass, float64(c.Now())); err == nil && used {
			return true, nil
		}
	}
	listed, err := pulls()
	if err != nil {
		return false, err
	}
	merged, closed, own := false, true, 0
	for _, pull := range listed {
		if !slices.ContainsFunc(runs, func(run storedRun) bool { return run.ID == pull.RunID }) {
			continue
		}
		own++
		merged = merged || pull.Remote.State == cstore.RemotePullStateMerged
		closed = closed && pull.Remote.State == cstore.RemotePullStateClosed
	}
	return merged || (own > 0 && closed), nil
}
