package observabilityhandler

import (
	"context"
	"errors"
	"slices"

	observabilitydomain "github.com/haandol/milo/server/internal/api/features/observability/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// CanaryRequests is what the canary asks of the requests feature: the day's canary request, made once.
type CanaryRequests interface {
	CreateCanary(ctx context.Context, actor *cstore.User, projectID, day, title, body string, deadline float64) (requestshandler.Request, bool, error)
}

// Canary is the factory canary of the installation's canary project (platform.Context.CanaryProject; none when
// empty). Once a UTC day it makes the fixed canary request, which goes the project's normal path under its
// limits and approvals; it judges whether that request's work reached an open pull request whose registered
// checks passed within the bound, and then ends the work and closes its pull requests without merging them,
// their branches deleted where the provider allows. It never merges, writes to a tracker, decides, answers or
// approves anything.
type Canary struct {
	ctx      *platform.Context
	requests CanaryRequests
}

// NewCanary is the canary of the context over the requests feature.
func NewCanary(c *platform.Context, requests CanaryRequests) *Canary {
	return &Canary{ctx: c, requests: requests}
}

// endedRequestStates are the states of a request whose work ended.
var endedRequestStates = []cstore.WorkRequestState{cstore.WorkRequestStateCancelled, cstore.WorkRequestStateNoChange, cstore.WorkRequestStateDone}

// canaryRecord is a stored record with its value and its object, which a write changes.
type canaryRecord[T any] struct {
	value  *T
	object *jsjson.Object
}

func canaryRecords[T any](ctx context.Context, c *platform.Context, kind store.Kind, projectID string) ([]canaryRecord[T], error) {
	raws, err := c.Store.List(ctx, kind, &projectID)
	if err != nil {
		return nil, err
	}
	out := make([]canaryRecord[T], 0, len(raws))
	for _, raw := range raws {
		value, err := decode[T](kind, raw)
		if err != nil {
			return nil, err
		}
		parsed, err := jsjson.ParseBytes(raw)
		if err != nil {
			return nil, err
		}
		object, ok := parsed.(*jsjson.Object)
		if !ok {
			return nil, domain.NewError(domain.InvalidInput)
		}
		out = append(out, canaryRecord[T]{value: value, object: object})
	}
	return out, nil
}

// Due is the canary's duty at a scheduled dispatcher pass: every canary of the project still running is judged,
// every judged one not yet cleaned up is cleaned up, and the day's request is made unless the day has one. Each
// part's failure leaves it for the next pass and never stops the others or any other work.
func (k *Canary) Due(ctx context.Context) error {
	if k == nil || k.ctx.CanaryProject == "" {
		return nil
	}
	projectID := k.ctx.CanaryProject
	now := k.ctx.Now()
	requests, err := canaryRecords[cstore.WorkRequest](ctx, k.ctx, "requests", projectID)
	if err != nil {
		return err
	}
	today := observabilitydomain.CanaryDay(now)
	started := false
	var failures []error
	for _, request := range requests {
		canary := request.value.Canary
		if canary == nil {
			continue
		}
		started = started || canary.Day == today
		if canary.Outcome == cstore.WorkRequestCanaryOutcomeRunning {
			if err := k.judge(ctx, request.value, now); err != nil {
				failures = append(failures, err)
				continue
			}
		}
		if err := k.clean(ctx, request.value.ID); err != nil {
			failures = append(failures, err)
		}
	}
	if !started {
		failures = append(failures, k.start(ctx, projectID, today, now))
	}
	return errors.Join(failures...)
}

// start makes the day's canary request under the project's current administrator; a project that is missing,
// not active or without an enabled administrator gets none.
func (k *Canary) start(ctx context.Context, projectID, day string, now int64) error {
	admin, err := k.ctx.Administrator(ctx, projectID)
	if err != nil {
		return err
	}
	if admin == nil {
		return domain.NewError(domain.NotReady)
	}
	title, body := observabilitydomain.CanaryRequest(day)
	_, _, err = k.requests.CreateCanary(ctx, admin, projectID, day, title, body, float64(now+observabilitydomain.CanaryBoundMS))
	return err
}

// work is the canary request's own runs, the runs of the requests split or discovered from it, and the pull
// requests those runs published.
type canaryWork struct {
	runs  []*cstore.RunsClass
	pulls []*cstore.PullsClass
	// own are the pull requests of the canary request's own runs.
	own []*cstore.PullsClass
}

func (k *Canary) work(ctx context.Context, request *cstore.WorkRequest) (canaryWork, error) {
	var work canaryWork
	requests, err := canaryRecords[cstore.WorkRequest](ctx, k.ctx, "requests", request.ProjectID)
	if err != nil {
		return work, err
	}
	owned := map[string]bool{request.ID: true}
	for _, item := range requests {
		if parent, ok := item.value.ParentID.Get(); ok && parent == request.ID {
			owned[item.value.ID] = true
		}
	}
	runs, err := canaryRecords[cstore.RunsClass](ctx, k.ctx, "runs", request.ProjectID)
	if err != nil {
		return work, err
	}
	own := map[string]bool{}
	ofWork := map[string]bool{}
	for _, run := range runs {
		if run.value.RequestID != nil && owned[*run.value.RequestID] {
			work.runs = append(work.runs, run.value)
			ofWork[run.value.ID] = true
			own[run.value.ID] = *run.value.RequestID == request.ID
		}
	}
	pulls, err := canaryRecords[cstore.PullsClass](ctx, k.ctx, "pulls", request.ProjectID)
	if err != nil {
		return work, err
	}
	for _, pull := range pulls {
		if ofWork[pull.value.RunID] {
			work.pulls = append(work.pulls, pull.value)
			if own[pull.value.RunID] {
				work.own = append(work.own, pull.value)
			}
		}
	}
	return work, nil
}

// judge records a running canary as passed once a pull request of its own runs passes it before its deadline
// (see observabilitydomain.CanaryPassed), and as failed once the deadline came without one. The judgment is
// made once and kept.
func (k *Canary) judge(ctx context.Context, request *cstore.WorkRequest, now int64) error {
	canary := request.Canary
	passed := false
	if float64(now) < canary.Deadline {
		project, err := getValue[cstore.Project](ctx, k.ctx, "projects", request.ProjectID)
		if err != nil || project == nil {
			return err
		}
		profile, err := getValue[cstore.Profile](ctx, k.ctx, "profiles", project.ProfileID)
		if err != nil {
			return err
		}
		required := []string{}
		if profile != nil {
			required = profile.RequiredCi
		}
		work, err := k.work(ctx, request)
		if err != nil {
			return err
		}
		for _, pull := range work.own {
			passed = passed || observabilitydomain.CanaryPassed(pull, required)
		}
		if !passed {
			return nil
		}
	}
	outcome, action := cstore.WorkRequestCanaryOutcomeFailed, "canary.failed"
	if passed {
		outcome, action = cstore.WorkRequestCanaryOutcomePassed, "canary.passed"
	}
	actor, err := k.actor(ctx, request)
	if err != nil {
		return err
	}
	return k.ctx.Write(ctx, actor, request.ProjectID, action, request.ID, func(ctx context.Context) error {
		current, err := k.current(ctx, request.ID)
		if err != nil || current == nil || current.value.Canary == nil || current.value.Canary.Outcome != cstore.WorkRequestCanaryOutcomeRunning {
			return err
		}
		judged := canaryObject(current.object).Set("outcome", string(outcome)).Set("judgedAt", float64(now))
		_, err = k.ctx.Store.Put(ctx, "requests", jsjson.MustStringify(current.object.Clone().Set("canary", judged).Set("updatedAt", now)),
			int64(current.value.Revision))
		return err
	})
}

// clean ends a judged canary's work and closes its pull requests: the request and those split or discovered
// from it are ended (see requestshandler.EndWork), and once all their runs ended, every pull request they
// published is closed without merging, its branch deleted where the provider allows (see sourceport.Closer). A
// merged one is left as it is. The cleanup is recorded only once every close succeeded; until then each pass
// reads the provider again and tries again.
func (k *Canary) clean(ctx context.Context, id string) error {
	request, err := k.current(ctx, id)
	if err != nil || request == nil {
		return err
	}
	canary := request.value.Canary
	if canary == nil || canary.Outcome == cstore.WorkRequestCanaryOutcomeRunning || canary.CleanedAt != nil {
		return nil
	}
	actor, err := k.actor(ctx, request.value)
	if err != nil {
		return err
	}
	// The work is ended once; a later pass only waits for its runs to end.
	if !slices.Contains(endedRequestStates, request.value.State) {
		if err := k.ctx.Write(ctx, actor, request.value.ProjectID, "canary.ended", id, func(ctx context.Context) error {
			current, err := k.current(ctx, id)
			if err != nil || current == nil {
				return err
			}
			return requestshandler.EndWork(ctx, k.ctx, current.value)
		}); err != nil {
			return err
		}
	}
	work, err := k.work(ctx, request.value)
	if err != nil {
		return err
	}
	// A run still stopping may still publish: the pull requests are final once every run ended.
	for _, run := range work.runs {
		if !domain.RunEnded(run.Status) {
			return nil
		}
	}
	if len(work.pulls) > 0 {
		if err := k.closePulls(ctx, request.value.ProjectID, actor, work.pulls); err != nil {
			return err
		}
	}
	now := k.ctx.Now()
	return k.ctx.Write(ctx, actor, request.value.ProjectID, "canary.cleaned", id, func(ctx context.Context) error {
		current, err := k.current(ctx, id)
		if err != nil || current == nil || current.value.Canary == nil || current.value.Canary.CleanedAt != nil {
			return err
		}
		cleaned := canaryObject(current.object).Set("cleanedAt", float64(now))
		_, err = k.ctx.Store.Put(ctx, "requests", jsjson.MustStringify(current.object.Clone().Set("canary", cleaned).Set("updatedAt", now)),
			int64(current.value.Revision))
		return err
	})
}

// closePulls closes each pull request that is not merged through the project's connection. Right before each
// write the actor must still administer the project, and the project must still be active: a paused project gets
// no automatic external change.
func (k *Canary) closePulls(ctx context.Context, projectID, actorID string, pulls []*cstore.PullsClass) error {
	closer, ok := k.ctx.Source.(sourceport.Closer)
	if !ok {
		return domain.NewError(domain.NotReady)
	}
	project, err := getValue[cstore.Project](ctx, k.ctx, "projects", projectID)
	if err != nil {
		return err
	}
	if project == nil {
		return domain.NewError(domain.NotFound)
	}
	secret, err := k.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return err
	}
	credential := platform.SourceCredential(secret)
	authorize := func(ctx context.Context) error {
		current, err := k.ctx.Project(ctx, actorID, projectID, cstore.Admin)
		if err != nil {
			return err
		}
		return k.ctx.Active(current)
	}
	var failures []error
	for _, pull := range pulls {
		if pull.Remote.State == cstore.RemotePullStateMerged {
			continue
		}
		remote := pull.Remote
		if _, err := closer.ClosePull(ctx, project.Connection, credential, &remote, authorize); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

// actor is who the canary's writes are recorded as: the project's current administrator, or else the canary's
// requester while still enabled.
func (k *Canary) actor(ctx context.Context, request *cstore.WorkRequest) (string, error) {
	admin, err := k.ctx.Administrator(ctx, request.ProjectID)
	if err != nil {
		return "", err
	}
	if admin != nil {
		return admin.ID, nil
	}
	return request.InitiatorID, nil
}

func (k *Canary) current(ctx context.Context, id string) (*canaryRecord[cstore.WorkRequest], error) {
	raw, err := k.ctx.Store.Get(ctx, "requests", id)
	if err != nil || raw == nil {
		return nil, err
	}
	value, err := decode[cstore.WorkRequest]("requests", raw)
	if err != nil {
		return nil, err
	}
	parsed, err := jsjson.ParseBytes(raw)
	if err != nil {
		return nil, err
	}
	object, ok := parsed.(*jsjson.Object)
	if !ok {
		return nil, domain.NewError(domain.InvalidInput)
	}
	return &canaryRecord[cstore.WorkRequest]{value: value, object: object}, nil
}

// canaryObject is a copy of the canary member of a stored request.
func canaryObject(request *jsjson.Object) *jsjson.Object {
	canary, _ := request.Object("canary")
	if canary == nil {
		return jsjson.NewObject()
	}
	return canary.Clone()
}

func getValue[T any](ctx context.Context, c *platform.Context, kind store.Kind, id string) (*T, error) {
	raw, err := c.Store.Get(ctx, kind, id)
	if err != nil || raw == nil {
		return nil, err
	}
	return decode[T](kind, raw)
}
