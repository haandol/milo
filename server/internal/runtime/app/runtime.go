// Package app is the work runtime's AgentCore application: one immutable work slot per AgentCore session,
// its control operations (probe, start, status, cancel, stall and a cached workspace's removal) and the
// private HTTP surface AgentCore calls, with the production and explicit development assemblies and their
// graceful shutdown.
//
// HTTP never runs work. A start validates the job's signed object grants, answers before any object is read,
// and the round then downloads and verifies its input, runs it in the task behind the trusted model gateway,
// and uploads its output once. A journal keeps only the session's identity and observations, so a restart
// never reconstructs grants or repeats work: an unfinished slot becomes unknown until the canonical caller
// reconciles it.
package app

import (
	"context"
	"encoding/json"
	"errors"
	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/gateway"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/runtime/task"
	"github.com/haandol/milo/server/internal/runtime/watch"
	"github.com/haandol/milo/server/internal/runtime/workflowartifacts"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// TerminationGrace is how long a cancel waits for the work to end before it reports the outcome unknown.
const TerminationGrace = domain.TerminationGraceMS * time.Millisecond

// probeTimeout bounds one readiness probe.
const probeTimeout = 60 * time.Second

// sessionPattern is the form of an AgentCore session identifier the runtime accepts.
var sessionPattern = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:-]{0,255}$`)

var (
	revisionPattern    = regexp.MustCompile(`^[a-f0-9]{40}$`)
	fingerprintPattern = regexp.MustCompile(`^[a-f0-9]{64}$`)
)

// Options configure a Runtime.
type Options struct {
	// Revision is the built image's source revision, read from its sealed revision file.
	Revision string
	// Model is the configured model; empty means the model is not configured and the runtime is not ready.
	Model string
	// Task runs the rounds and probes; a task that is also a task.Discarder removes cached workspaces.
	Task task.Task
	// Grants says which signed object URLs a start may name.
	Grants objects.Options
	// ModelBackend authenticates model requests. It is probed only after the native sandbox probe; nil means
	// the model is not ready.
	ModelBackend gateway.Backend
	// StateFile is the session's journal; empty keeps no journal.
	StateFile string

	// now is the monotonic clock of active and quiet times; nil means time.Now.
	now func() time.Time
	// termination is how long a cancel waits; zero means TerminationGrace.
	termination time.Duration
}

// slot is the session's one job. Its observation and activeSince are guarded by the runtime's mutex.
type slot struct {
	fingerprint string
	observation contract.RuntimeObservation
	ctx         context.Context
	cancel      context.CancelFunc
	done        chan struct{}
	activeSince time.Time
	active      bool
	// watch is the work's running model process and its quiet time; a stall order stops it through this.
	watch *watch.Watch
}

// probeCall is a probe in flight that concurrent probes share.
type probeCall struct {
	done   chan struct{}
	result contract.RuntimeProbe
}

// Runtime is one AgentCore session's work runtime: one immutable work slot belongs to the session for its
// whole lifetime. It is safe for concurrent use.
type Runtime struct {
	options     Options
	now         func() time.Time
	termination time.Duration
	lifecycle   context.Context
	stop        context.CancelFunc

	// serial orders binding, starts and removals, as the session sees them one at a time.
	serial sync.Mutex
	// writes orders journal writes.
	writes sync.Mutex

	mu            sync.Mutex
	slot          *slot
	sessionID     string
	closing       bool
	lastReadiness *contract.RuntimeProbeReadiness
	probing       *probeCall
	initialized   chan struct{}
	restoreErr    error
}

// New returns the runtime for options. A revision or model outside the probe's contract is refused.
func New(options Options) (*Runtime, error) {
	if !revisionPattern.MatchString(options.Revision) || jsjson.DecodedLength(options.Model) > 200 {
		return nil, fail(contract.InvalidInput)
	}
	if options.Task == nil {
		return nil, fail(contract.InvalidInput)
	}
	r := &Runtime{options: options, now: options.now, termination: options.termination}
	if r.now == nil {
		r.now = time.Now
	}
	if r.termination <= 0 {
		r.termination = TerminationGrace
	}
	r.lifecycle, r.stop = context.WithCancel(context.Background())
	return r, nil
}

// Answer is what a control answers: a contract.RuntimeObservation, contract.RuntimeProbe or
// contract.RuntimeDiscard.
type Answer = any

// Invoke runs one control operation of the session. A control for another revision is not ready; a session
// other than the one the runtime is bound to conflicts; a status, cancel or stall must name the slot's exact
// job and input. The call is not bound to its caller: an operation runs to its answer even when the caller
// went away, as the AgentCore contract requires.
func (r *Runtime) Invoke(control contract.RuntimeControl, sessionID string) (Answer, error) {
	if !validControl(control) {
		return nil, fail(contract.InvalidInput)
	}
	if control.ExpectedRevision != r.options.Revision {
		return nil, fail(contract.RuntimeErrorNotReady)
	}
	r.serial.Lock()
	err := r.bind(sessionID)
	r.serial.Unlock()
	if err != nil {
		return nil, err
	}
	switch control.Operation {
	case contract.Probe:
		return r.probe()
	case contract.PurpleStart:
		return r.start(contract.RuntimeStart{
			Version: control.Version, Operation: contract.FluffyStart, WorkID: *control.WorkID,
			ExpectedRevision: control.ExpectedRevision, Input: *control.Input, Output: *control.Output,
		})
	case contract.Discard:
		var hook *contract.DiscardHook
		if value, ok := control.Hook.Get(); ok {
			hook = &value
		}
		return r.discard(hook)
	}
	if err := r.identity(*control.WorkID, *control.InputDigest); err != nil {
		return nil, err
	}
	switch control.Operation {
	case contract.Cancel:
		return r.cancel(), nil
	case contract.Stall:
		return r.stall(*control.QuietMS), nil
	}
	return r.observation(), nil
}

// validControl checks the control against the runtime contract.
func validControl(control contract.RuntimeControl) bool {
	raw, err := json.Marshal(control)
	if err != nil {
		return false
	}
	return contract.Validate("runtimeControl", raw) == nil
}

// bind restores the session's journal once and binds the runtime to sessionID, its only session.
func (r *Runtime) bind(sessionID string) error {
	if err := r.initialize(); err != nil {
		return err
	}
	if !sessionPattern.MatchString(sessionID) {
		return fail(contract.InvalidInput)
	}
	r.mu.Lock()
	if r.sessionID != "" {
		bound := r.sessionID
		r.mu.Unlock()
		if bound != sessionID {
			return fail(contract.Conflict)
		}
		return nil
	}
	r.sessionID = sessionID
	r.mu.Unlock()
	return r.persist()
}

// initialize restores the journal the first time; a restore that failed fails every later call alike.
func (r *Runtime) initialize() error {
	r.mu.Lock()
	if r.initialized != nil {
		done := r.initialized
		r.mu.Unlock()
		<-done
		return r.restoreErr
	}
	r.initialized = make(chan struct{})
	r.mu.Unlock()
	r.restoreErr = r.restore()
	close(r.initialized)
	return r.restoreErr
}

var terminal = map[contract.RuntimeObservationState]bool{
	contract.Succeeded: true, contract.RuntimeObservationStateFailed: true,
	contract.RuntimeObservationStateCancelled: true, contract.RuntimeObservationStateUnknown: true,
}

// journal is the session's saved identity and observation. It never holds a grant or the reported step.
type journal struct {
	Version     int64                        `json:"version"`
	SessionID   string                       `json:"sessionId"`
	Fingerprint *string                      `json:"fingerprint"`
	Observation *contract.RuntimeObservation `json:"observation"`
}

// restore reads the journal. An unreadable or invalid journal, or one of another revision, is an unknown
// outcome; an unfinished job in it becomes unknown and is never run again.
func (r *Runtime) restore() error {
	if r.options.StateFile == "" {
		return nil
	}
	raw, err := os.ReadFile(r.options.StateFile)
	if errors.Is(err, fs.ErrNotExist) {
		return nil
	}
	unknown := fail(contract.RuntimeErrorOutcomeUnknown)
	if err != nil {
		return unknown
	}
	saved, ok := parseJournal(raw)
	if !ok {
		return unknown
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	r.sessionID = saved.SessionID
	if saved.Observation == nil || saved.Fingerprint == nil {
		return nil
	}
	observation := *saved.Observation
	if observation.Revision != r.options.Revision {
		return unknown
	}
	if !terminal[observation.State] || !observation.Terminated {
		code := contract.RuntimeErrorOutcomeUnknown
		observation.State = contract.RuntimeObservationStateUnknown
		observation.Error = &code
		if !observation.Terminated && observation.StartedAt != nil {
			observation.ActiveMS = max(observation.ActiveMS, time.Now().UnixMilli()-*observation.StartedAt)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan struct{})
	close(done)
	r.slot = &slot{
		fingerprint: *saved.Fingerprint, observation: observation, ctx: ctx, cancel: cancel, done: done,
		watch: watch.New(nil, r.now),
	}
	return nil
}

// parseJournal reads a journal of exactly its four fields.
func parseJournal(raw []byte) (journal, bool) {
	var saved journal
	var fields map[string]json.RawMessage
	if json.Unmarshal(raw, &fields) != nil || len(fields) != 4 {
		return saved, false
	}
	for _, key := range []string{"version", "sessionId", "fingerprint", "observation"} {
		if _, ok := fields[key]; !ok {
			return saved, false
		}
	}
	var version float64
	if json.Unmarshal(fields["version"], &version) != nil || version != 1 {
		return saved, false
	}
	if json.Unmarshal(fields["sessionId"], &saved.SessionID) != nil {
		return saved, false
	}
	if length := jsjson.DecodedLength(saved.SessionID); length < 1 || length > 256 {
		return saved, false
	}
	if json.Unmarshal(fields["fingerprint"], &saved.Fingerprint) != nil ||
		(saved.Fingerprint != nil && !fingerprintPattern.MatchString(*saved.Fingerprint)) {
		return saved, false
	}
	if string(fields["observation"]) != "null" {
		var observation contract.RuntimeObservation
		if contract.Decode("runtimeObservation", fields["observation"], &observation) != nil {
			return saved, false
		}
		saved.Observation = &observation
	}
	saved.Version = 1
	return saved, true
}

// persist writes the journal atomically and durably, after every earlier write.
func (r *Runtime) persist() error {
	if r.options.StateFile == "" {
		return nil
	}
	r.writes.Lock()
	defer r.writes.Unlock()
	r.mu.Lock()
	if r.sessionID == "" {
		r.mu.Unlock()
		return nil
	}
	saved := journal{Version: 1, SessionID: r.sessionID}
	if r.slot != nil {
		fingerprint := r.slot.fingerprint
		// The reported step is display only: it is never recovery evidence, so the journal omits it.
		observation := r.slot.observation
		observation.Phase = contract.Nullable[contract.RuntimeObservationPhase]{}
		saved.Fingerprint, saved.Observation = &fingerprint, &observation
	}
	r.mu.Unlock()
	body, err := compact(saved)
	if err != nil {
		return err
	}
	path := r.options.StateFile
	directory := filepath.Dir(path)
	if err := os.MkdirAll(directory, 0o700); err != nil {
		return err
	}
	file, err := os.OpenFile(path+".next", os.O_WRONLY|os.O_CREATE|os.O_TRUNC, 0o600)
	if err != nil {
		return err
	}
	_, err = file.Write(body)
	if err == nil {
		err = file.Sync()
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return err
	}
	if err := os.Rename(path+".next", path); err != nil {
		return err
	}
	dir, err := os.Open(directory)
	if err != nil {
		return err
	}
	err = dir.Sync()
	if closeErr := dir.Close(); err == nil {
		err = closeErr
	}
	return err
}

// observation is the slot's observation as status reads answer it.
func (r *Runtime) observation() contract.RuntimeObservation {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.observationLocked()
}

func (r *Runtime) observationLocked() contract.RuntimeObservation {
	s := r.slot
	result := s.observation
	if !result.Terminated && s.active {
		elapsed := float64(r.now().Sub(s.activeSince)) / float64(time.Millisecond)
		result.ActiveMS = max(result.ActiveMS, int64(math.Ceil(elapsed)))
	}
	result.QuietMS = nil
	if !result.Terminated {
		if quiet, waiting := s.watch.Quiet(); waiting {
			ms := quiet.Milliseconds()
			result.QuietMS = &ms
		}
	}
	return result
}

// identity checks that a control names the slot's exact job and input.
func (r *Runtime) identity(workID, inputDigest string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.slot == nil {
		return fail(contract.RuntimeErrorNotFound)
	}
	if r.slot.observation.WorkID != workID || r.slot.observation.InputDigest != inputDigest {
		return fail(contract.Conflict)
	}
	return nil
}

// finishedOther reports whether the slot holds a job other than workID whose end is confirmed. A job that still
// runs, or whose outcome is unknown, is not finished.
func (r *Runtime) finishedOther(workID string) bool {
	r.mu.Lock()
	s := r.slot
	if s == nil || s.observation.WorkID == workID || !terminal[s.observation.State] {
		r.mu.Unlock()
		return false
	}
	r.mu.Unlock()
	// The job's last journal write may still change its outcome to unknown.
	<-s.done
	r.mu.Lock()
	defer r.mu.Unlock()
	return s.observation.Terminated && s.observation.State != contract.RuntimeObservationStateUnknown
}

// discard removes the session's cached workspace, after its `before_remove` hook, once its request ended. Work
// still running in the session refuses it; the session's finished work is untouched.
func (r *Runtime) discard(hook *contract.DiscardHook) (Answer, error) {
	r.serial.Lock()
	defer r.serial.Unlock()
	r.mu.Lock()
	if r.closing {
		r.mu.Unlock()
		return nil, fail(contract.RuntimeErrorNotReady)
	}
	if r.slot != nil && !r.slot.observation.Terminated {
		r.mu.Unlock()
		return nil, fail(contract.Conflict)
	}
	session := r.sessionID
	r.mu.Unlock()
	var result task.DiscardResult
	if discarder, ok := r.options.Task.(task.Discarder); ok {
		var err error
		if result, err = discarder.Discard(r.lifecycle, hook); err != nil {
			return nil, err
		}
	}
	return contract.RuntimeDiscard{
		Version: 1, SessionID: session, Revision: r.options.Revision, Discarded: result.Discarded, Hook: result.Hook,
	}, nil
}

func notReadyReadiness() contract.RuntimeProbeReadiness { return contract.RuntimeProbeReadiness{} }

func (r *Runtime) probeResult(readiness contract.RuntimeProbeReadiness, code *contract.RuntimeError, failure *contract.ProbeFailure) contract.RuntimeProbe {
	result := contract.RuntimeProbe{
		Version: 1, Revision: r.options.Revision, Model: r.options.Model, Readiness: readiness, Error: code,
	}
	if failure != nil {
		result.Failure = contract.Of(*failure)
	}
	return result
}

// probe answers readiness. An unconfigured model, or work running in the session, is not ready without a
// probe; once the session has work, its last readiness stands. Otherwise the task's actual native probe runs
// first, and only a ready isolation lets the model be probed; concurrent probes share one.
func (r *Runtime) probe() (Answer, error) {
	notReady := contract.RuntimeErrorNotReady
	r.mu.Lock()
	switch {
	case r.closing:
		r.mu.Unlock()
		return nil, fail(contract.RuntimeErrorNotReady)
	case strings.TrimSpace(r.options.Model) == "":
		r.mu.Unlock()
		return r.probeResult(notReadyReadiness(), &notReady, nil), nil
	case r.lastReadiness != nil && r.slot != nil:
		readiness := *r.lastReadiness
		r.mu.Unlock()
		return r.probeResult(readiness, nil, nil), nil
	case r.slot != nil && !r.slot.observation.Terminated:
		r.mu.Unlock()
		return r.probeResult(notReadyReadiness(), &notReady, nil), nil
	}
	call := r.probing
	if call != nil {
		r.mu.Unlock()
		<-call.done
		return call.result, nil
	}
	call = &probeCall{done: make(chan struct{})}
	r.probing = call
	r.mu.Unlock()
	call.result = r.runProbe()
	r.mu.Lock()
	r.probing = nil
	r.mu.Unlock()
	close(call.done)
	return call.result, nil
}

func (r *Runtime) runProbe() contract.RuntimeProbe {
	ctx, cancel := context.WithTimeout(r.lifecycle, probeTimeout)
	defer cancel()
	readiness := notReadyReadiness()
	err := func() error {
		reported, err := r.options.Task.Probe(ctx)
		if err != nil {
			return err
		}
		readiness = reported
		if err := requireReadiness(readiness); err != nil {
			return err
		}
		if err := r.probeModel(ctx); err != nil {
			return &Error{
				Code:    codeOf(err, contract.ToolUnavailable),
				Failure: &contract.ProbeFailure{Stage: contract.Model},
			}
		}
		return nil
	}()
	if err != nil {
		code := codeOf(err, contract.ToolUnavailable)
		return r.probeResult(readiness, &code, failureOf(err))
	}
	readiness.ModelConfigured = true
	r.mu.Lock()
	saved := readiness
	r.lastReadiness = &saved
	r.mu.Unlock()
	return r.probeResult(readiness, nil, nil)
}

func (r *Runtime) probeModel(ctx context.Context) error {
	if r.options.ModelBackend == nil {
		return fail(contract.RuntimeErrorNotReady)
	}
	return gateway.ProbeModel(ctx, r.options.ModelBackend)
}

// requireReadiness accepts only a native runtime with the pinned Codex CLI, adr-writer and ontology-writer.
func requireReadiness(readiness contract.RuntimeProbeReadiness) error {
	pinned := func(value *string, version string) bool { return value != nil && *value == version }
	if !readiness.Runtime || !pinned(readiness.Codex, contract.CodexVersion) ||
		!pinned(readiness.AdrWriter, contract.ToolVersion) || !pinned(readiness.OntologyWriter, contract.ToolVersion) {
		return fail(contract.ToolUnavailable)
	}
	return nil
}

// start binds the session's slot to the start. The same start again answers the slot's observation; any other
// conflicts. A new slot's grants are validated and its journal written before it answers, and its work runs
// after: the answer comes before any object is read.
func (r *Runtime) start(start contract.RuntimeStart) (Answer, error) {
	r.serial.Lock()
	defer r.serial.Unlock()
	fingerprint, err := workflowartifacts.Fingerprint(start)
	if err != nil {
		return nil, fail(contract.InvalidInput)
	}
	r.mu.Lock()
	if r.slot != nil {
		defer r.mu.Unlock()
		if r.slot.fingerprint != fingerprint {
			return nil, fail(contract.Conflict)
		}
		return r.observationLocked(), nil
	}
	if r.closing {
		r.mu.Unlock()
		return nil, fail(contract.RuntimeErrorNotReady)
	}
	r.mu.Unlock()
	if err := objects.ValidateGrants(start, r.options.Grants); err != nil {
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	s := &slot{
		fingerprint: fingerprint,
		observation: contract.RuntimeObservation{
			Version: 1, WorkID: start.WorkID, InputDigest: start.Input.Sha256,
			Revision: r.options.Revision, State: contract.Starting,
		},
		ctx: ctx, cancel: cancel, done: make(chan struct{}), watch: watch.New(nil, r.now),
	}
	r.mu.Lock()
	s.observation.SessionID = r.sessionID
	r.slot = s
	r.mu.Unlock()
	if err := r.persist(); err != nil {
		r.mu.Lock()
		r.unknownLocked(s)
		r.mu.Unlock()
		close(s.done)
		return nil, fail(contract.RuntimeErrorOutcomeUnknown)
	}
	go func() {
		defer close(s.done)
		r.execute(s, start)
	}()
	return r.observation(), nil
}

// withGatewayUsage is the result of work that its allowance stopped, with the usage the model gateway counted
// when that is more than Codex reported, or when Codex reported none: a stopped work's tokens are never counted
// as fewer than its model calls used.
func withGatewayUsage(result *contract.RuntimeResult, broker *gateway.Gateway) *contract.RuntimeResult {
	if result == nil || result.Candidate == nil || broker == nil {
		return result
	}
	input, output := broker.Tokens()
	counted := input + output
	if counted == 0 {
		return result
	}
	if reported, ok := result.Usage.Get(); ok {
		total := reported.InputTokens + reported.OutputTokens
		if reported.TotalTokens != nil {
			total = *reported.TotalTokens
		}
		if total >= counted {
			return result
		}
		marked := *result
		usage := reported
		usage.InputTokens, usage.OutputTokens, usage.TotalTokens = input, output, &counted
		marked.Usage = contract.Of(usage)
		return &marked
	}
	marked := *result
	marked.Usage = contract.Of(contract.RuntimeResultUsage{InputTokens: input, OutputTokens: output, TotalTokens: &counted})
	return &marked
}

// unknownLocked marks the slot's outcome unknown.
func (r *Runtime) unknownLocked(s *slot) {
	code := contract.RuntimeErrorOutcomeUnknown
	s.observation.State = contract.RuntimeObservationStateUnknown
	s.observation.Error = &code
}

// execute runs the slot's round: download and verify the input, run it behind the model gateway, and upload
// its output once. Only a round whose end the task proved has an output; its state becomes terminal only once
// the upload confirmed it.
func (r *Runtime) execute(s *slot, start contract.RuntimeStart) {
	var (
		gatewayMu   sync.Mutex
		modelBroker *gateway.Gateway
		output      *contract.RuntimeOutput
		completed   contract.RuntimeObservationState
		taskInvoked bool
		expired     atomic.Bool
		// spent is set once the work's model calls used the tokens left in its allowance.
		spent    atomic.Bool
		deadline *time.Timer
	)
	stopDeadline := func() {
		r.mu.Lock()
		defer r.mu.Unlock()
		if deadline != nil {
			deadline.Stop()
		}
	}
	outputOf := func(result *contract.RuntimeResult, code *contract.RuntimeError) *contract.RuntimeOutput {
		return &contract.RuntimeOutput{
			Version: 1, WorkID: start.WorkID, InputDigest: start.Input.Sha256, Revision: r.options.Revision,
			ActiveMS: s.observation.ActiveMS, Terminated: true, Result: result, Error: code,
		}
	}
	err := func() error {
		payload, err := objects.DownloadInput(s.ctx, start, r.options.Grants)
		if err != nil {
			return err
		}
		if s.ctx.Err() != nil {
			return fail(contract.RuntimeErrorCancelled)
		}
		if strings.TrimSpace(r.options.Model) == "" {
			return fail(contract.RuntimeErrorNotReady)
		}
		var remaining float64
		var tokens *float64
		if payload.Kind == contract.Perform && payload.Work != nil {
			tokens = payload.Work.RemainingTokens
			run := payload.Work.Run
			if (run.Model != nil && *run.Model != r.options.Model) ||
				(run.ToolVersion != nil && *run.ToolVersion != contract.CodexVersion) {
				return fail(contract.RuntimeErrorNotReady)
			}
			remaining = payload.Work.RemainingMS
		} else if payload.RemainingMS != nil {
			remaining = *payload.RemainingMS
		}
		if float64(start.Output.ExpiresAt) <= float64(time.Now().UnixMilli())+remaining+float64(domain.TerminationGraceMS) {
			return fail(contract.InvalidInput)
		}
		taskInvoked = true
		outcome := r.options.Task.Run(s.ctx, payload, task.Hooks{
			Ready: func(ctx context.Context, readiness contract.RuntimeProbeReadiness) (string, error) {
				broker, err := r.ready(s, readiness)
				if err != nil {
					return "", &task.Error{Code: codeOf(err, contract.ToolUnavailable)}
				}
				gatewayMu.Lock()
				modelBroker = broker
				gatewayMu.Unlock()
				// The work stops once its model calls used the tokens left in its allowance, as it does
				// at the end of its active time.
				if tokens != nil {
					broker.LimitTokens(int64(math.Floor(*tokens)), func() {
						spent.Store(true)
						s.cancel()
					})
				}
				return broker.BaseURL(), nil
			},
			Started: func(at int64) {
				r.mu.Lock()
				if s.active {
					r.mu.Unlock()
					return
				}
				s.active, s.activeSince = true, r.now()
				s.observation.StartedAt = &at
				s.observation.State = contract.RuntimeObservationStateRunning
				deadline = time.AfterFunc(time.Duration(remaining*float64(time.Millisecond)), func() {
					expired.Store(true)
					s.cancel()
				})
				r.mu.Unlock()
				go func() {
					if r.persist() != nil {
						s.cancel()
					}
				}()
			},
			// Display only: status reads answer the step; the journal never keeps it.
			Phase: func(phase contract.RuntimeObservationPhase) {
				r.mu.Lock()
				defer r.mu.Unlock()
				if !s.observation.Terminated && s.observation.State == contract.RuntimeObservationStateRunning {
					s.observation.Phase = contract.Of(phase)
				}
			},
			Watch: s.watch,
		})
		r.mu.Lock()
		defer r.mu.Unlock()
		s.observation.ActiveMS = outcome.ActiveMS
		s.observation.Terminated = outcome.Terminated
		if !outcome.Terminated {
			return fail(contract.RuntimeErrorOutcomeUnknown)
		}
		result := outcome.Result
		interrupted := result != nil && result.Candidate != nil && result.Interrupted != nil && *result.Interrupted
		code := outcome.Error
		if expired.Load() || spent.Load() {
			exhausted := contract.RuntimeErrorBudgetExhausted
			code = &exhausted
			gatewayMu.Lock()
			broker := modelBroker
			gatewayMu.Unlock()
			result = withGatewayUsage(result, broker)
		}
		if code == nil {
			var fallback contract.RuntimeError
			switch {
			case s.ctx.Err() != nil:
				fallback = contract.RuntimeErrorCancelled
			case interrupted:
				fallback = contract.InvalidInput
			case result == nil:
				fallback = contract.InternalError
			}
			if fallback != "" {
				code = &fallback
			}
		}
		s.observation.Error = code
		switch {
		case code == nil:
			completed = contract.Succeeded
		case *code == contract.RuntimeErrorCancelled:
			completed = contract.RuntimeObservationStateCancelled
		default:
			completed = contract.RuntimeObservationStateFailed
		}
		now := time.Now().UnixMilli()
		s.observation.CompletedAt = &now
		if code != nil && result != nil && result.Candidate != nil {
			marked := *result
			interrupted := true
			marked.Interrupted = &interrupted
			result = &marked
		}
		output = outputOf(result, code)
		return nil
	}()
	if err != nil {
		r.mu.Lock()
		code := codeOf(err, contract.ProviderUnavailable)
		if s.ctx.Err() != nil && !taskInvoked {
			code = contract.RuntimeErrorCancelled
		}
		// A task that could not confirm its end cannot attest cleanup; it must return a confirmed outcome.
		s.observation.Terminated = s.observation.Terminated || (!taskInvoked && code != contract.RuntimeErrorOutcomeUnknown)
		if !s.observation.Terminated {
			code = contract.RuntimeErrorOutcomeUnknown
		}
		s.observation.Error = &code
		if !s.observation.Terminated {
			s.observation.State = contract.RuntimeObservationStateUnknown
			s.observation.CompletedAt = nil
		} else {
			completed = contract.RuntimeObservationStateFailed
			if code == contract.RuntimeErrorCancelled {
				completed = contract.RuntimeObservationStateCancelled
			}
			now := time.Now().UnixMilli()
			s.observation.CompletedAt = &now
			failure := code
			output = outputOf(nil, &failure)
		}
		r.mu.Unlock()
	}
	stopDeadline()
	gatewayMu.Lock()
	broker := modelBroker
	gatewayMu.Unlock()
	if broker != nil {
		if broker.Close() != nil {
			r.mu.Lock()
			r.unknownLocked(s)
			r.mu.Unlock()
			output = nil
		}
	}
	if output != nil && broker != nil {
		extended := withModelCalls(*output, broker.Calls(), start.Output.MaxBytes)
		output = &extended
	}
	err = r.persist()
	if err == nil && output != nil {
		var upload contract.RuntimeObservationUpload
		upload, err = objects.UploadOutput(context.Background(), start, *output, r.options.Grants)
		if err == nil {
			r.mu.Lock()
			s.observation.Upload = &upload
			s.observation.State = completed
			r.mu.Unlock()
		}
	}
	if err != nil {
		r.mu.Lock()
		r.unknownLocked(s)
		r.mu.Unlock()
	}
	if r.persist() != nil {
		r.mu.Lock()
		r.unknownLocked(s)
		r.mu.Unlock()
	}
}

// ready is the round's readiness hook: the task's native probe passed, so the model is probed and the
// loopback model gateway started for the round.
func (r *Runtime) ready(s *slot, readiness contract.RuntimeProbeReadiness) (*gateway.Gateway, error) {
	if err := requireReadiness(readiness); err != nil {
		return nil, err
	}
	if s.ctx.Err() != nil {
		return nil, fail(contract.RuntimeErrorCancelled)
	}
	if err := r.probeModel(s.ctx); err != nil {
		return nil, err
	}
	broker, err := gateway.Start(s.ctx, r.options.Model, r.options.ModelBackend)
	if err != nil {
		return nil, err
	}
	readiness.ModelConfigured = true
	r.mu.Lock()
	r.lastReadiness = &readiness
	r.mu.Unlock()
	return broker, nil
}

// stall passes the conductor step's stall order to the running model process: it stops as stalled only if it
// has written nothing for at least quietMS by now, and the work ends as with any stalled process.
func (r *Runtime) stall(quietMS int64) contract.RuntimeObservation {
	r.mu.Lock()
	s := r.slot
	terminated := s.observation.Terminated
	r.mu.Unlock()
	if !terminated {
		s.watch.Stall(time.Duration(quietMS) * time.Millisecond)
	}
	return r.observation()
}

// cancel stops the slot's work and waits for its end at most the termination grace; a work that did not end
// by then is unknown.
func (r *Runtime) cancel() contract.RuntimeObservation {
	r.mu.Lock()
	s := r.slot
	terminated := s.observation.Terminated
	r.mu.Unlock()
	if !terminated {
		s.cancel()
	}
	timer := time.NewTimer(r.termination)
	defer timer.Stop()
	select {
	case <-s.done:
	case <-timer.C:
		r.mu.Lock()
		if !s.observation.Terminated {
			r.unknownLocked(s)
		}
		r.mu.Unlock()
	}
	return r.observation()
}

// Ping is the AgentCore health answer.
type Ping struct {
	// Status is Healthy, or HealthyBusy while the session's job has not settled.
	Status string `json:"status"`
	// TimeOfLastUpdate is the time of the answer, in Unix seconds.
	TimeOfLastUpdate int64 `json:"time_of_last_update"`
}

// The health statuses AgentCore reads.
const (
	Healthy     = "Healthy"
	HealthyBusy = "HealthyBusy"
)

// Ping answers HealthyBusy while the session's job runs, uploads or has not reached a terminal state, so
// AgentCore keeps the session; Healthy otherwise.
func (r *Runtime) Ping() Ping {
	r.mu.Lock()
	busy := r.slot != nil && (!r.slot.observation.Terminated || !terminal[r.slot.observation.State])
	r.mu.Unlock()
	status := Healthy
	if busy {
		status = HealthyBusy
	}
	return Ping{Status: status, TimeOfLastUpdate: time.Now().Unix()}
}

// Close refuses new work, stops probes and removals, cancels the session's job as a cancel does, and waits for
// the journal writes in progress.
func (r *Runtime) Close() {
	r.mu.Lock()
	r.closing = true
	initialized := r.initialized
	r.mu.Unlock()
	r.stop()
	if initialized != nil {
		<-initialized
	}
	r.mu.Lock()
	hasSlot := r.slot != nil
	r.mu.Unlock()
	if hasSlot {
		r.cancel()
	}
	r.writes.Lock()
	r.writes.Unlock() //nolint:staticcheck // waits for the write in progress
}
