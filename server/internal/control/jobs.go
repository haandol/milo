package control

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"slices"
	"sort"
	"sync"
	"time"

	profilehandler "github.com/haandol/milo/server/internal/api/features/profile/handler"
	"github.com/haandol/milo/server/internal/api/features/review/handler/automation"
	ticketsdomain "github.com/haandol/milo/server/internal/api/features/tickets/domain"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	"github.com/haandol/milo/server/internal/api/services"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/store"
)

// ProcessSlots are the local controller's work slots; the runner owns the shared execution allowance.
const ProcessSlots = 2

// jobAccess is the minimum standing a deferred action needs.
type jobAccess string

const (
	adminAccess       jobAccess = "admin"
	contributorAccess jobAccess = "contributor"
	// businessModelAccess admits administrators and designated domain experts, who own business-model meaning.
	businessModelAccess jobAccess = "business_model"
)

// jobRule is what a deferred action needs before its intent is recorded and again before it executes: the kind
// of its target, the standing of its actor, and whether it names the target's revision.
type jobRule struct {
	kind     store.Kind
	access   jobAccess
	revision bool
}

var jobRules = map[cstore.ControlAction]jobRule{
	cstore.BaselineAdopt:   {"baselines", adminAccess, true},
	cstore.OntologyAdopt:   {"ontologies", businessModelAccess, true},
	cstore.BaselinePublish: {"baselines", adminAccess, true},
	cstore.PullClassify:    {"pulls", contributorAccess, false},
	cstore.PolicyValidate:  {"policies", contributorAccess, true},
	cstore.PullMerge:       {"pulls", adminAccess, false},
	cstore.RunPublish:      {"runs", contributorAccess, false},
	cstore.EventsPoll:      {"eventConnections", adminAccess, false},
}

// jobInput is what a control job asks for.
type jobInput struct {
	projectID        string
	action           cstore.ControlAction
	targetID         string
	expectedRevision *float64
	exampleIDs       []string
}

// controlJob is a stored control job: its contract value and its stored body, read as a record in the stored key
// order only by what writes or answers it — most readers of a list look at the value alone.
type controlJob struct {
	value *cstore.ControlJob
	raw   json.RawMessage
}

func parseJob(raw json.RawMessage) (*controlJob, error) {
	var value cstore.ControlJob
	if err := cstore.Decode("controlJobs", raw, &value); err != nil {
		return nil, err
	}
	return &controlJob{value: &value, raw: raw}, nil
}

// record is the job's record in the stored key order.
func (job *controlJob) record() (*jsjson.Object, error) {
	parsed, err := jsjson.ParseBytes(job.raw)
	object, ok := parsed.(*jsjson.Object)
	if err != nil || !ok {
		return nil, domain.NewError(domain.InternalError)
	}
	return object, nil
}

func listJobs(ctx context.Context, c *platform.Context, projectID *string) ([]*controlJob, error) {
	raws, err := c.Store.List(ctx, "controlJobs", projectID)
	if err != nil {
		return nil, err
	}
	jobs := make([]*controlJob, len(raws))
	for i, raw := range raws {
		if jobs[i], err = parseJob(raw); err != nil {
			return nil, err
		}
	}
	return jobs, nil
}

func requireJob(ctx context.Context, c *platform.Context, id string) (*controlJob, error) {
	raw, err := c.Store.Require(ctx, "controlJobs", id)
	if err != nil {
		return nil, err
	}
	return parseJob(raw)
}

// putJob writes the job's record as it is changed by change, expecting its stored revision.
func putJob(ctx context.Context, c *platform.Context, current *controlJob, change func(record *jsjson.Object)) (*controlJob, error) {
	record, err := current.record()
	if err != nil {
		return nil, err
	}
	change(record)
	raw, err := c.Store.Put(ctx, "controlJobs", jsjson.MustStringify(record), int64(current.value.Revision))
	if err != nil {
		return nil, err
	}
	return parseJob(raw)
}

// resumable reports whether a job records its progress, as a rubric validation does, so it continues in a later
// pass instead of being lost.
func resumable(job *cstore.ControlJob) bool {
	_, ok := job.Progress.Get()
	return ok
}

// detachable reports whether a job's process may let go of it to continue in a later pass: only a validation
// follows that signal.
func detachable(action cstore.ControlAction) bool { return action == cstore.PolicyValidate }

// OwnPassWaits reports whether a queued job that has not started waits which only a pass of its own may run — any
// job but a validation (see Jobs.Tick) — whichever process holds the work beside the ticks now.
func OwnPassWaits(ctx context.Context, s *services.Services) (bool, error) {
	jobs, err := listJobs(ctx, s.Ctx, nil)
	if err != nil {
		return false, err
	}
	return slices.ContainsFunc(jobs, func(job *controlJob) bool {
		return job.value.State == cstore.ControlJobStateQueued && !detachable(job.value.Action)
	}), nil
}

// activeJob is a job this process runs.
type activeJob struct {
	mu        sync.Mutex
	job       *controlJob
	abandoned bool
	// detach ends this process's part of a job that can continue in a later pass.
	detach   context.Context
	stop     context.CancelFunc
	finished chan struct{}
}

func (e *activeJob) current() *controlJob {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.job
}

func (e *activeJob) isAbandoned() bool {
	e.mu.Lock()
	defer e.mu.Unlock()
	return e.abandoned
}

func (e *activeJob) abandon() {
	e.mu.Lock()
	e.abandoned = true
	e.mu.Unlock()
}

// Jobs runs the control jobs web requests record: only a worker or a dispatcher pass executes the long remote and
// model operations they ask for, at most ProcessSlots at a time in one process. Each job's actor is authorized
// again before it runs, its outcome lands only on the running record it claimed, and an outcome a process cannot
// confirm — it closed before the job ended, its store stopped admitting — is recorded as unknown, never as done.
// A rubric validation records its progress on its job and continues in a later pass. Its methods are safe for
// concurrent use.
type Jobs struct {
	s       *services.Services
	actions jobActions

	mu        sync.Mutex
	active    map[string]*activeJob
	uncertain map[string]*controlJob
	// resumed are running validations recovery left to continue in this process.
	resumed    map[string]bool
	stopping   bool
	recovering bool
	ticking    *flight
	closing    *flight
	failure    *domain.Error
}

// flight is an operation callers share: done closes once err is set.
type flight struct {
	done chan struct{}
	err  error
}

// NewJobs makes the control jobs of the services; nothing runs before the first Tick.
func NewJobs(s *services.Services) *Jobs {
	return &Jobs{s: s, actions: servicesActions{s}, active: map[string]*activeJob{}, uncertain: map[string]*controlJob{}, resumed: map[string]bool{}}
}

func validRevision(revision *float64) bool {
	if revision == nil {
		return true
	}
	value := *revision
	return value == math.Trunc(value) && math.Abs(value) <= 1<<53-1 && value > 0
}

func (j *Jobs) authorize(ctx context.Context, actor *cstore.User, input jobInput) error {
	rule, ok := jobRules[input.action]
	if !ok || !validRevision(input.expectedRevision) || (rule.revision && input.expectedRevision == nil) {
		return domain.NewError(domain.InvalidInput)
	}
	c := j.s.Ctx
	var err error
	switch rule.access {
	case businessModelAccess:
		_, err = c.BusinessModelOwner(ctx, actor.ID, input.projectID)
	case adminAccess:
		_, err = c.Project(ctx, actor.ID, input.projectID, cstore.Admin)
	default:
		_, err = c.Project(ctx, actor.ID, input.projectID, cstore.Contributor)
	}
	if err != nil {
		return err
	}
	raw, err := c.Store.Require(ctx, rule.kind, input.targetID)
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
		return domain.NewError(domain.InternalError)
	}
	if target.ProjectID != input.projectID {
		return domain.NewError(domain.NotFound)
	}
	if input.action == cstore.EventsPoll && !(c.Events != nil && ticketsdomain.PolledTracker(c.Events, target.Provider)) {
		return domain.NewError(domain.NotReady)
	}
	if input.expectedRevision != nil && target.Revision != *input.expectedRevision {
		return domain.NewError(domain.Conflict)
	}
	if input.action == cstore.RunPublish && target.RequestID != nil && *target.RequestID != "" {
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

// jobActions are the services' operations the jobs run.
type jobActions interface {
	Adopt(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error)
	AdoptOntology(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error)
	PublishBaseline(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*automation.Pull, error)
	Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error)
	Validate(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, exampleIDs []string,
		step *automation.ValidationStep) (*automation.Policy, error)
	Merge(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error)
	PublishRun(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error)
	Poll(ctx context.Context, actor *cstore.User, id string) (int, error)
}

// servicesActions are the composed services' operations.
type servicesActions struct{ s *services.Services }

func (a servicesActions) Adopt(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error) {
	return a.s.Baselines.Adopt(ctx, actor, projectID, id, revision)
}

func (a servicesActions) AdoptOntology(ctx context.Context, actor *cstore.User, projectID, id string, revision int64) (json.RawMessage, error) {
	return a.s.Baselines.AdoptOntology(ctx, actor, projectID, id, revision, profilehandler.OntologyAdopted)
}

func (a servicesActions) PublishBaseline(ctx context.Context, actor *cstore.User, projectID, id string, revision float64) (*automation.Pull, error) {
	return a.s.Delivery.PublishBaseline(ctx, actor, projectID, id, revision)
}

func (a servicesActions) Classify(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error) {
	return a.s.Automation.Classify(ctx, actor, projectID, id)
}

func (a servicesActions) Validate(ctx context.Context, actor *cstore.User, projectID, id string, revision float64, exampleIDs []string,
	step *automation.ValidationStep) (*automation.Policy, error) {
	return a.s.Automation.Validate(ctx, actor, projectID, id, revision, exampleIDs, step)
}

func (a servicesActions) Merge(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error) {
	return a.s.Automation.Merge(ctx, actor, projectID, id)
}

func (a servicesActions) PublishRun(ctx context.Context, actor *cstore.User, projectID, id string) (*automation.Pull, error) {
	return a.s.Delivery.PublishRun(ctx, actor, projectID, id)
}

func (a servicesActions) Poll(ctx context.Context, actor *cstore.User, id string) (int, error) {
	return a.s.Intake.Poll(ctx, actor, id, 0, nil)
}

func (j *Jobs) isStopping() bool {
	j.mu.Lock()
	defer j.mu.Unlock()
	return j.stopping
}

// Enqueue records the actor's intent to run action on the target of the project — at the target's revision when
// the action names one, with the examples of a validation — once the actor passes the action's admission, and
// answers the stored job. The same intent still queued or running is answered instead of a second job. Intent is
// refused (not_ready) once this process stops.
func (j *Jobs) Enqueue(ctx context.Context, actor *cstore.User, projectID string, action cstore.ControlAction, targetID string,
	revision *float64, exampleIDs []string) (json.RawMessage, error) {
	if j.isStopping() {
		return nil, domain.NewError(domain.NotReady)
	}
	input := jobInput{projectID: projectID, action: action, targetID: targetID, expectedRevision: revision,
		exampleIDs: append([]string{}, exampleIDs...)}
	c := j.s.Ctx
	var answer json.RawMessage
	err := c.Write(ctx, actor.ID, projectID, "control_job.queued", targetID, func(ctx context.Context) error {
		if j.isStopping() {
			return domain.NewError(domain.NotReady)
		}
		if err := j.authorize(ctx, actor, input); err != nil {
			return err
		}
		jobs, err := listJobs(ctx, c, &projectID)
		if err != nil {
			return err
		}
		examples := string(jsjson.MustStringify(stringValues(input.exampleIDs)))
		for _, job := range jobs {
			v := job.value
			if v.ActorID == actor.ID && v.Action == action && v.TargetID == targetID && sameRevision(v.ExpectedRevision, revision) &&
				string(jsjson.MustStringify(stringValues(v.ExampleIDS))) == examples &&
				(v.State == cstore.ControlJobStateQueued || v.State == cstore.ControlJobStateRunning) {
				if j.isStopping() {
					return domain.NewError(domain.NotReady)
				}
				object, err := job.record()
				if err != nil {
					return err
				}
				answer = jsjson.MustStringify(object)
				return nil
			}
		}
		if j.isStopping() {
			return domain.NewError(domain.NotReady)
		}
		entity, err := c.Entity(projectID, "")
		if err != nil {
			return err
		}
		record := entity.Object()
		var expected any
		if revision != nil {
			expected = *revision
		}
		record.Set("projectId", projectID).Set("action", string(action)).Set("targetId", targetID).
			Set("expectedRevision", expected).Set("exampleIds", stringValues(input.exampleIDs)).Set("actorId", actor.ID).
			Set("state", string(cstore.ControlJobStateQueued)).Set("result", nil).Set("error", nil).
			Set("startedAt", nil).Set("completedAt", nil)
		answer, err = c.Store.Put(ctx, "controlJobs", jsjson.MustStringify(record), 0)
		return err
	})
	if err != nil {
		return nil, err
	}
	return answer, nil
}

func sameRevision(a, b *float64) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

func stringValues(values []string) []any {
	out := make([]any, len(values))
	for i, value := range values {
		out[i] = value
	}
	return out
}

// TickOptions tune a Tick.
type TickOptions struct {
	// DetachableOnly admits only the jobs that can continue in a later pass (a validation, see HandOver), for a
	// pass that must hand over in time: any other job runs to its end whatever it is told, so it stays queued for
	// a pass of its own (see OwnPassWaits).
	DetachableOnly bool
}

// Tick admits queued jobs while this process has a free slot, and continues the validations recovery left to it;
// it answers once each admitted job started, without waiting for any to end. A tick while one runs waits for that
// one; a failure stops this process's admission for good and is answered by every later Tick.
func (j *Jobs) Tick(ctx context.Context, options TickOptions) error {
	j.mu.Lock()
	if j.failure != nil {
		defer j.mu.Unlock()
		return j.failure
	}
	if j.stopping || j.recovering {
		j.mu.Unlock()
		return nil
	}
	if f := j.ticking; f != nil {
		j.mu.Unlock()
		<-f.done
		return f.err
	}
	f := &flight{done: make(chan struct{})}
	j.ticking = f
	j.mu.Unlock()
	err := safely(func() error { return j.admitQueued(ctx, options.DetachableOnly) })
	j.mu.Lock()
	if err != nil {
		j.failedLocked(err)
	}
	j.ticking = nil
	f.err = err
	failure := j.failure
	j.mu.Unlock()
	close(f.done)
	if failure != nil {
		return failure
	}
	return nil
}

// safely runs operation, answering a panic as an error.
func safely(operation func() error) (err error) {
	defer func() {
		if recovered := recover(); recovered != nil {
			err = fmt.Errorf("%w: %v", platform.ErrPanicked, recovered)
		}
	}()
	return operation()
}

func (j *Jobs) admitQueued(ctx context.Context, detachableOnly bool) error {
	j.mu.Lock()
	full := len(j.active) >= ProcessSlots
	j.mu.Unlock()
	if full {
		return nil
	}
	c := j.s.Ctx
	jobs, err := listJobs(ctx, c, nil)
	if err != nil {
		return err
	}
	j.mu.Lock()
	var candidates []*controlJob
	for _, job := range jobs {
		v := job.value
		if (v.State == cstore.ControlJobStateQueued && (!detachableOnly || detachable(v.Action))) ||
			(v.State == cstore.ControlJobStateRunning && j.resumed[v.ID] && j.active[v.ID] == nil) {
			candidates = append(candidates, job)
		}
	}
	j.mu.Unlock()
	sort.SliceStable(candidates, func(a, b int) bool { return candidates[a].value.CreatedAt < candidates[b].value.CreatedAt })
	for _, job := range candidates {
		j.mu.Lock()
		full := j.stopping || len(j.active) >= ProcessSlots
		j.mu.Unlock()
		if full {
			break
		}
		var claimed *controlJob
		err := c.Store.Atomic(ctx, func(ctx context.Context) error {
			claimed = nil
			if j.isStopping() {
				return nil
			}
			current, err := requireJob(ctx, c, job.value.ID)
			if err != nil {
				return err
			}
			j.mu.Lock()
			resumed := j.resumed[current.value.ID]
			j.mu.Unlock()
			// A validation an earlier pass left running continues with its recorded progress.
			if current.value.State == cstore.ControlJobStateRunning && resumed {
				claimed = current
				return nil
			}
			if j.isStopping() || current.value.State != cstore.ControlJobStateQueued {
				return nil
			}
			claimed, err = putJob(ctx, c, current, func(record *jsjson.Object) {
				record.Set("state", string(cstore.ControlJobStateRunning)).Set("startedAt", c.Now()).Set("updatedAt", c.Now())
			})
			return err
		})
		if err != nil {
			return err
		}
		j.mu.Lock()
		delete(j.resumed, job.value.ID)
		j.mu.Unlock()
		if claimed == nil {
			continue
		}
		if j.isStopping() {
			j.mu.Lock()
			j.uncertain[claimed.value.ID] = claimed
			j.mu.Unlock()
			if err := j.markUnknown(ctx, claimed); err != nil {
				return err
			}
			continue
		}
		detach, stop := context.WithCancel(context.WithoutCancel(ctx))
		entry := &activeJob{job: claimed, detach: detach, stop: stop, finished: make(chan struct{})}
		j.mu.Lock()
		j.active[claimed.value.ID] = entry
		j.mu.Unlock()
		go j.run(context.WithoutCancel(ctx), entry, claimed)
	}
	return nil
}

// run executes an admitted job; a failure to record its outcome abandons it and stops this process's admission.
func (j *Jobs) run(ctx context.Context, entry *activeJob, claimed *controlJob) {
	defer func() {
		entry.stop()
		j.mu.Lock()
		if j.active[claimed.value.ID] == entry {
			delete(j.active, claimed.value.ID)
		}
		j.mu.Unlock()
		close(entry.finished)
	}()
	if err := safely(func() error { return j.execute(ctx, entry) }); err != nil {
		entry.abandon()
		j.mu.Lock()
		j.uncertain[claimed.value.ID] = claimed
		j.failedLocked(err)
		j.mu.Unlock()
	}
}

func (j *Jobs) failedLocked(err error) {
	if j.failure == nil {
		j.failure = domain.NewError(domain.Safe(err).Code)
	}
	j.stopping = true
}

func (j *Jobs) execute(ctx context.Context, entry *activeJob) error {
	job := entry.current()
	v := job.value
	actions, c := j.actions, j.s.Ctx
	var result any
	var code *string
	detached := false
	err := safely(func() error {
		actor, err := c.User(ctx, v.ActorID)
		if err != nil {
			return err
		}
		input := jobInput{projectID: v.ProjectID, action: v.Action, targetID: v.TargetID, expectedRevision: v.ExpectedRevision,
			exampleIDs: v.ExampleIDS}
		if err := j.authorize(ctx, actor, input); err != nil {
			return err
		}
		if j.isStopping() || entry.isAbandoned() {
			return errAbandoned
		}
		revision := func() int64 { return int64(*v.ExpectedRevision) }
		switch v.Action {
		case cstore.BaselineAdopt:
			raw, err := actions.Adopt(ctx, actor, v.ProjectID, v.TargetID, revision())
			if err != nil {
				return err
			}
			result, err = jsjson.ParseBytes(raw)
			return err
		case cstore.OntologyAdopt:
			raw, err := actions.AdoptOntology(ctx, actor, v.ProjectID, v.TargetID, revision())
			if err != nil {
				return err
			}
			result, err = jsjson.ParseBytes(raw)
			return err
		case cstore.BaselinePublish:
			pull, err := actions.PublishBaseline(ctx, actor, v.ProjectID, v.TargetID, *v.ExpectedRevision)
			if err != nil {
				return err
			}
			result = pull.Object
		case cstore.PullClassify:
			pull, err := actions.Classify(ctx, actor, v.ProjectID, v.TargetID)
			if err != nil {
				return err
			}
			result = pull.Object
		case cstore.PolicyValidate:
			step := &automation.ValidationStep{Progress: progressOf(v), Detach: entry.detach,
				Record: func(ctx context.Context, progress automation.ValidationProgress) error {
					return j.record(ctx, entry, progress)
				}}
			policy, err := actions.Validate(ctx, actor, v.ProjectID, v.TargetID, *v.ExpectedRevision, v.ExampleIDS, step)
			if err != nil {
				return err
			}
			result = policy.Object
		case cstore.PullMerge:
			pull, err := actions.Merge(ctx, actor, v.ProjectID, v.TargetID)
			if err != nil {
				return err
			}
			result = pull.Object
		case cstore.RunPublish:
			pull, err := actions.PublishRun(ctx, actor, v.ProjectID, v.TargetID)
			if err != nil {
				return err
			}
			result = pull.Object
		case cstore.EventsPoll:
			count, err := actions.Poll(ctx, actor, v.TargetID)
			if err != nil {
				return err
			}
			result = jsjson.Obj("count", count)
		}
		return nil
	})
	if errors.Is(err, errAbandoned) {
		entry.abandon()
		j.mu.Lock()
		j.uncertain[v.ID] = job
		j.mu.Unlock()
		return nil
	}
	if err != nil {
		result = nil
		detached = errors.Is(err, runtimeplatform.ErrWorkDetached)
		failed := string(domain.Safe(err).Code)
		code = &failed
	}
	// The pass ended while the validation's review kept running; the next pass continues it.
	if entry.isAbandoned() || detached {
		return nil
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requireJob(ctx, c, v.ID)
		if err != nil {
			return err
		}
		if entry.isAbandoned() || current.value.State != cstore.ControlJobStateRunning || current.value.Revision != entry.current().value.Revision {
			return nil
		}
		state := cstore.ControlJobStateCompleted
		var failure any
		if code != nil {
			failure = *code
			state = cstore.ControlJobStateFailed
			if *code == string(domain.OutcomeUnknown) {
				state = cstore.ControlJobStateUnknown
			}
		}
		_, err = putJob(ctx, c, current, func(record *jsjson.Object) {
			record.Set("result", result).Set("error", failure).Set("state", string(state)).
				Set("completedAt", c.Now()).Set("updatedAt", c.Now())
		})
		return err
	})
}

// errAbandoned is an admitted job this process let go of before it began: its outcome is unknown.
var errAbandoned = errors.New("the job was abandoned before it began")

// progressOf is the progress a validation recorded on its job; nil for none.
func progressOf(job *cstore.ControlJob) *automation.ValidationProgress {
	progress, ok := job.Progress.Get()
	if !ok {
		return nil
	}
	return &automation.ValidationProgress{Rows: slices.Clone(progress.Rows), Used: progress.Used, WorkID: progress.WorkID,
		Since: progress.Since, Consumed: slices.Clone(progress.Consumed)}
}

// record records a running validation's progress; the job's next write expects this revision.
func (j *Jobs) record(ctx context.Context, entry *activeJob, progress automation.ValidationProgress) error {
	c := j.s.Ctx
	var recorded *controlJob
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requireJob(ctx, c, entry.current().value.ID)
		if err != nil {
			return err
		}
		if entry.isAbandoned() || current.value.State != cstore.ControlJobStateRunning || current.value.Revision != entry.current().value.Revision {
			return domain.NewError(domain.Conflict)
		}
		recorded, err = putJob(ctx, c, current, func(record *jsjson.Object) {
			record.Set("progress", progress.Object()).Set("updatedAt", c.Now())
		})
		return err
	})
	if err != nil {
		return err
	}
	entry.mu.Lock()
	entry.job = recorded
	entry.mu.Unlock()
	return nil
}

// Quiet reports, without waiting, whether no job of this process runs.
func (j *Jobs) Quiet() bool {
	j.mu.Lock()
	defer j.mu.Unlock()
	return len(j.active) == 0
}

// Idle waits until every job this process runs has ended or stopped, and answers the failure that stopped its
// admission.
func (j *Jobs) Idle() error {
	j.drain()
	j.mu.Lock()
	defer j.mu.Unlock()
	if j.failure != nil {
		return j.failure
	}
	return nil
}

func (j *Jobs) entries() []*activeJob {
	j.mu.Lock()
	defer j.mu.Unlock()
	entries := make([]*activeJob, 0, len(j.active))
	for _, entry := range j.active {
		entries = append(entries, entry)
	}
	return entries
}

func (j *Jobs) drain() {
	for {
		entries := j.entries()
		if len(entries) == 0 {
			return
		}
		for _, entry := range entries {
			<-entry.finished
		}
	}
}

// Detach ends this process's part of every job that can continue later, such as a validation following a review,
// and waits until those jobs stopped; other jobs run to their end.
func (j *Jobs) Detach() {
	for _, entry := range j.entries() {
		entry.stop()
	}
	j.drain()
}

// HandOver ends this process's part of every job that can continue later, as Detach does, and waits only until
// those jobs stopped, keeping their progress for the next process to continue; the other jobs go on.
func (j *Jobs) HandOver() {
	entries := j.entries()
	for _, entry := range entries {
		entry.stop()
	}
	// Only a validation follows the signal; every other job runs to its end whatever it says.
	for _, entry := range entries {
		if detachable(entry.current().value.Action) {
			<-entry.finished
		}
	}
}

func (j *Jobs) markUnknown(ctx context.Context, job *controlJob) error {
	c := j.s.Ctx
	err := c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := requireJob(ctx, c, job.value.ID)
		if err != nil {
			return err
		}
		if current.value.State != cstore.ControlJobStateRunning || current.value.Revision != job.value.Revision {
			return nil
		}
		_, err = putJob(ctx, c, current, func(record *jsjson.Object) {
			record.Set("state", string(cstore.ControlJobStateUnknown)).Set("result", nil).
				Set("error", string(domain.OutcomeUnknown)).Set("completedAt", nil).Set("updatedAt", c.Now())
		})
		return err
	})
	if err != nil {
		return err
	}
	j.mu.Lock()
	delete(j.uncertain, job.value.ID)
	j.mu.Unlock()
	return nil
}

// Recover prepares this process to run the jobs an ended one left: it never reruns an interrupted operation, nor
// overwrites an outcome committed after the scan, so each job left running is recorded as unknown — but a rubric
// validation with recorded progress, which is continued instead: its judged cases stay judged and the review it
// started is followed, never started again. It refuses (not_ready) while this process runs a job or a tick.
func (j *Jobs) Recover(ctx context.Context) error {
	j.mu.Lock()
	if len(j.active) > 0 || j.ticking != nil || j.recovering {
		j.mu.Unlock()
		return domain.NewError(domain.NotReady)
	}
	j.recovering = true
	j.mu.Unlock()
	defer func() {
		j.mu.Lock()
		j.recovering = false
		j.mu.Unlock()
	}()
	jobs, err := listJobs(ctx, j.s.Ctx, nil)
	if err != nil {
		return err
	}
	for _, job := range jobs {
		if job.value.State != cstore.ControlJobStateRunning {
			continue
		}
		if resumable(job.value) {
			j.mu.Lock()
			j.resumed[job.value.ID] = true
			j.mu.Unlock()
			continue
		}
		if err := j.markUnknown(ctx, job); err != nil {
			return err
		}
	}
	return nil
}

// Close stops admission and waits for the jobs this process runs within timeout (TerminationGraceMS when none is
// given; a negative one is invalid_input); jobs still running then are abandoned and recorded as unknown within
// what is left of it, and a late result never completes them. Every call shares the first one's close. It answers
// outcome_unknown when a job had to be abandoned or its record could not be made in time, and the failure that
// stopped admission otherwise.
func (j *Jobs) Close(ctx context.Context, timeout ...time.Duration) error {
	j.mu.Lock()
	if f := j.closing; f != nil {
		j.mu.Unlock()
		<-f.done
		return f.err
	}
	wait := time.Duration(TerminationGraceMS) * time.Millisecond
	if len(timeout) > 0 {
		wait = timeout[0]
	}
	if wait < 0 {
		j.mu.Unlock()
		return domain.NewError(domain.InvalidInput)
	}
	j.stopping = true
	f := &flight{done: make(chan struct{})}
	j.closing = f
	j.mu.Unlock()
	f.err = j.shutdown(context.WithoutCancel(ctx), wait)
	close(f.done)
	return f.err
}

func (j *Jobs) shutdown(ctx context.Context, timeout time.Duration) error {
	deadline := time.Now().Add(timeout)
	j.mu.Lock()
	idle := j.ticking == nil && len(j.active) == 0
	j.mu.Unlock()
	// With nothing to wait for, the drain has ended whatever the time.
	drained := idle || within(func() {
		j.mu.Lock()
		ticking := j.ticking
		j.mu.Unlock()
		if ticking != nil {
			<-ticking.done
		}
		j.drain()
	}, timeout)
	if !drained {
		for _, entry := range j.entries() {
			entry.abandon()
			job := entry.current()
			j.mu.Lock()
			j.uncertain[job.value.ID] = job
			j.mu.Unlock()
		}
	}
	// A fenced or unavailable store may leave running rows intact; the next lease owner recovers them.
	j.mu.Lock()
	certain := len(j.uncertain) == 0
	j.mu.Unlock()
	recorded := certain || within(func() {
		j.mu.Lock()
		uncertain := make([]*controlJob, 0, len(j.uncertain))
		for _, job := range j.uncertain {
			uncertain = append(uncertain, job)
		}
		j.mu.Unlock()
		for _, job := range uncertain {
			if err := safely(func() error { return j.markUnknown(ctx, job) }); err != nil {
				j.mu.Lock()
				j.failedLocked(err)
				j.mu.Unlock()
				return
			}
		}
	}, max(0, time.Until(deadline)))
	j.mu.Lock()
	failure := j.failure
	j.mu.Unlock()
	if failure != nil {
		return failure
	}
	if !drained || !recorded {
		return domain.NewError(domain.OutcomeUnknown)
	}
	return nil
}

// within runs work and reports whether it ended within timeout; work that did not goes on.
func within(work func(), timeout time.Duration) bool {
	done := make(chan struct{})
	go func() {
		defer close(done)
		work()
	}()
	timer := time.NewTimer(timeout)
	defer timer.Stop()
	select {
	case <-done:
		return true
	case <-timer.C:
		select {
		case <-done:
			return true
		default:
			return false
		}
	}
}
