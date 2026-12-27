package runtimeplatform

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"time"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// PollMS is the pause between two status reads of the work a call follows.
const PollMS = 500

// ReadPauseMS is how soon a step that follows the work reads its status again after a read: the poll, and the
// authority and output reads before the next status read. A longer pause between two failed reads — the state
// machine's wait between steps, a lost or replaced conductor — had no step reading, so it never counts as
// unanswered time.
const ReadPauseMS = 5_000

// Scope is whom an execution is for: its project, the actor and, for a run's work, the run.
type Scope struct {
	ProjectID string
	ActorID   string
	RunID     *string
}

// Facts are what an execution record says about how the execution went.
type Facts struct {
	State       cstore.RuntimeExecutionState
	Terminated  bool
	ActiveMS    *float64
	StartedAt   *float64
	CompletedAt *float64
	Phase       cstore.Nullable[cstore.RuntimeExecutionPhase]
	Collected   *bool
	Unanswered  cstore.Nullable[cstore.RuntimeExecutionUnanswered]
}

// Attempt is one execution a call sent or follows.
type Attempt struct {
	ID             string
	SessionID      string
	Record         *cstore.RuntimeExecution
	Touched        bool
	MayHaveStarted bool
	Terminated     bool
	Observed       *rt.RuntimeObservation
	Output         *rt.RuntimeOutput
	// Lost is set when the session no longer holds the execution, as a release that replaced it confirms; it
	// never ran out.
	Lost bool
	// Silent is set when the step stopped the work because its status reads went unanswered for the stall time.
	Silent bool
}

// ProcessOf is the model process a stall of this work names: a change run's plan plans, its evaluation
// evaluates and its build modifies; other work names none.
func ProcessOf(input rt.RuntimeInput) *cstore.RuntimeExecutionProcess {
	if input.Kind != rt.Perform || input.Work == nil || input.Work.Run.Kind != rt.RuntimeReviewEvidenceSessionProfileStageChange {
		return nil
	}
	process := cstore.RuntimeExecutionProcessModifying
	if input.Work.Phase != nil {
		switch *input.Work.Phase {
		case rt.Plan:
			process = cstore.RuntimeExecutionProcessPlanning
		case rt.Evaluate:
			process = cstore.RuntimeExecutionProcessEvaluating
		}
	}
	return &process
}

// ToolReadiness is what the runtime reports about its tools: the runner port's readiness has the shape of the
// runtime probe's.
type ToolReadiness = rt.RuntimeProbeReadiness

// Unavailable is the readiness of a runtime that cannot be reached: nothing is ready.
func Unavailable() ToolReadiness { return ToolReadiness{} }

// ModelCallRound is the round an execution's collected output describes, for its agent trace. It is the runner
// port's type, which no Go domain package holds yet.
type ModelCallRound struct {
	// WorkID is the execution the calls belong to.
	WorkID string
	// Model is the model the execution's result names; nil when it ended without one.
	Model *string
	Calls []rt.ModelCall
	// Interrupted is set when the execution ended without a complete result.
	Interrupted bool
}

// RoundOf is the round an execution's collected output describes.
func RoundOf(workID string, output rt.RuntimeOutput, interrupted bool) ModelCallRound {
	round := ModelCallRound{WorkID: workID, Calls: output.ModelCalls, Interrupted: interrupted}
	if output.Result != nil {
		round.Model = output.Result.Model
	}
	if round.Calls == nil {
		round.Calls = []rt.ModelCall{}
	}
	return round
}

// Domain is err when it is a public failure, and an unavailable provider otherwise.
func Domain(err error) error {
	var public *domain.Error
	if errors.As(err, &public) {
		return err
	}
	return domain.NewError(domain.ProviderUnavailable)
}

// Infrastructure are the failure categories of the runtime's own readiness, grants and start that a later
// attempt may not meet.
var Infrastructure = []domain.Code{domain.ProviderUnavailable, domain.ToolUnavailable, domain.NotReady}

// FollowFatal are the failures of reading an execution's result or status that following it again would not
// overcome.
var FollowFatal = []domain.Code{domain.Conflict, domain.ProviderDenied, domain.Forbidden, domain.InvalidInput, domain.NotReady}

// ErrWorkDetached is the end of a call whose step ended while its work kept running. It is the core error of
// that name, which no Go domain package holds yet.
var ErrWorkDetached = errors.New("the step ended while its work kept running")

// ErrStartRefused is why a call sent nothing after recording its execution: the record was settled as never
// started meanwhile (a later step following it, or a read of the run's executions), or the step or run no
// longer waits for it. It is a conflict (domain.Conflict); the work never started.
var ErrStartRefused = fmt.Errorf("the recorded execution is settled or no longer awaited; nothing was sent: %w",
	domain.NewError(domain.Conflict))

// Pause waits one poll. It fails with ErrWorkDetached when detach (the end of the caller's step, nil for none)
// ends first and ctx has not, and with what stopped answers for ctx's error when ctx ends.
func Pause(ctx, detach context.Context, stopped func(error) error) error {
	return pauseFor(PollMS*time.Millisecond, ctx, detach, stopped)
}

// pauseFor is Pause for a wait of d.
func pauseFor(d time.Duration, ctx, detach context.Context, stopped func(error) error) error {
	timer := time.NewTimer(d)
	defer timer.Stop()
	var detached <-chan struct{}
	if detach != nil {
		detached = detach.Done()
	}
	if ctx.Err() == nil && (detach == nil || detach.Err() == nil) {
		select {
		case <-timer.C:
			return nil
		case <-ctx.Done():
		case <-detached:
		}
	}
	if ctx.Err() == nil && detach != nil && detach.Err() != nil {
		return ErrWorkDetached
	}
	return stopped(ctx.Err())
}

// SessionFor is the runtime session of one task. A request's modifying rounds (its builds, and its pull
// request's conflict resolution and CI repair rounds) share one session, so the session storage keeps their
// workspace between rounds. Every other task, reviews, check re-runs and a change run's plan and evaluation
// phases included, gets its own, so neither a plan nor an evaluation reaches the request's workspace. The name
// derives only from the project and request identifiers.
//
// Each attempt stops its session when it ends, which flushes the session storage. If that stop was lost and the
// previous compute still holds its finished task, the runtime rejects the new start as a conflict before it
// runs; that is a confirmed rejection, so the round retries as an infrastructure failure (not_ready) after this
// attempt's own stop, on a fresh compute.
func SessionFor(input rt.RuntimeInput, id string) string {
	if input.Kind == rt.Perform && input.Work != nil && input.Work.Run.Kind == rt.RuntimeReviewEvidenceSessionProfileStageChange &&
		(input.Work.Phase == nil || *input.Work.Phase == rt.RuntimeWorkInputPhaseBuild) {
		owner := input.Work.Run.ID
		if input.Work.Run.RequestID != nil {
			owner = *input.Work.Run.RequestID
		}
		return ChangeSession(input.Work.Run.ProjectID, owner)
	}
	return "milo-work-" + id
}

// ChangeSession is the session a request's (or a run's, without one) modifying rounds share.
func ChangeSession(projectID, owner string) string {
	digest := sha256.Sum256([]byte(projectID + "\x00" + owner))
	return changeSessionPrefix + hex.EncodeToString(digest[:])[:48]
}

const changeSessionPrefix = "milo-change-"

// sharedSession reports whether a request's modifying rounds share the session.
func sharedSession(sessionID string) bool { return strings.HasPrefix(sessionID, changeSessionPrefix) }

// stopUse is the use of the session that a stop after id (an execution, a removal or a probe) ends: id itself in
// the session a request's modifying rounds share, and none in a session only id ever used.
func stopUse(sessionID, id string) string {
	if sharedSession(sessionID) {
		return id
	}
	return ""
}

// ClientFailure is an execution whose outcome is unresolved, which makes it unsafe to continue: it is an
// unknown outcome that keeps the primary category of what went wrong, when there is one.
type ClientFailure struct {
	PrimaryCode domain.Code
}

func (f *ClientFailure) Error() string { return domain.OutcomeUnknown.Message() }

// Unwrap answers the unknown outcome first and then the primary category, so errors.As finds outcome_unknown.
func (f *ClientFailure) Unwrap() []error {
	if f.PrimaryCode == "" {
		return []error{domain.NewError(domain.OutcomeUnknown)}
	}
	return []error{domain.NewError(domain.OutcomeUnknown), domain.NewError(f.PrimaryCode)}
}
