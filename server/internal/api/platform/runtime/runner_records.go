package runtimeplatform

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"math"
	"regexp"
	"time"
	"unicode/utf8"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
	"github.com/haandol/milo/server/internal/runtime/gateway/objects"
	"github.com/haandol/milo/server/internal/store"
)

var (
	digestPattern = regexp.MustCompile(`^[a-f0-9]{64}$`)
	imagePattern  = regexp.MustCompile(`^[a-f0-9]{40}$`)
)

// objectKey is a job's object key, empty when the identity cannot have one.
func objectKey(id string, kind objects.ObjectKind) string {
	key, _ := objects.Key(id, kind)
	return key
}

// identity refuses a record whose object keys are not its own job's, or whose digest or image revision is not
// one (conflict).
func identity(record *cstore.RuntimeExecution) error {
	input, output := objectKey(record.ID, objects.InputObject), objectKey(record.ID, objects.OutputObject)
	return check(input != "" && record.InputKey == input && record.OutputKey == output &&
		digestPattern.MatchString(record.InputDigest) && imagePattern.MatchString(record.ImageRevision), domain.Conflict)
}

func decodeExecution(raw json.RawMessage) (*cstore.RuntimeExecution, error) {
	var record cstore.RuntimeExecution
	if err := cstore.Decode(string(executions), raw, &record); err != nil {
		return nil, err
	}
	return &record, nil
}

// save records changes (record keys and their values, as a spread over the stored record) on the execution's
// current record. The adapter's own observation of an execution is recorded whichever conductor's step made it:
// refusing it would read as a failed execution and stop work the current conductor follows. The write goes
// through even once the call that made it ended.
func (r *AgentCoreRunner) save(ctx context.Context, record *cstore.RuntimeExecution, changes *jsjson.Object) (*cstore.RuntimeExecution, error) {
	return r.saveRecord(store.OutsideStep(lasting(ctx)), record, changes)
}

// markSent records the call's own execution, which create recorded as Prepared, as sent, and is the only way a
// recorded execution becomes sent. The write is conditional on the record being still the Prepared one create
// made, and it runs under the caller's step check (it is no adapter observation): a later step that settled the
// record as never started (reattach, observeRecord, settleAttempt), a step that is no longer the run's current
// one, or a run that no longer waits for the execution (sending) refuses it, and the start is then never sent
// (ErrStartRefused).
func (r *AgentCoreRunner) markSent(ctx context.Context, record *cstore.RuntimeExecution, sending func(context.Context, string) error) (*cstore.RuntimeExecution, error) {
	var saved *cstore.RuntimeExecution
	err := r.store.Atomic(lasting(ctx), func(ctx context.Context) error {
		saved = nil
		stored, err := r.putPrepared(ctx, record, func() error {
			if sending != nil && sending(ctx, record.ID) != nil {
				return ErrStartRefused
			}
			return nil
		}, jsjson.Obj("state", string(cstore.RuntimeExecutionStateSent)))
		if err != nil {
			return err
		}
		if stored == nil {
			return ErrStartRefused
		}
		saved, err = decodeExecution(stored)
		return err
	})
	if err != nil {
		// A write lost to contention refused nothing; the call ends before the start and a later step begins again.
		if !domain.Contended(err) && (errors.Is(err, ErrStartRefused) || codeOf(err) == domain.Conflict) {
			return nil, ErrStartRefused
		}
		return nil, err
	}
	return saved, nil
}

// closeUnsent settles an execution that was never sent as finished (terminated, no active time), but only while
// it is still the Prepared record read: one its own call has marked sent meanwhile is left as it is, and closed
// is false. An adapter observation, it goes through whichever step makes it.
func (r *AgentCoreRunner) closeUnsent(ctx context.Context, record *cstore.RuntimeExecution) (closed bool, err error) {
	err = r.store.Atomic(store.OutsideStep(lasting(ctx)), func(ctx context.Context) error {
		stored, err := r.putPrepared(ctx, record, nil,
			jsjson.Obj("state", string(cstore.Finished), "terminated", true, "activeMs", float64(0)))
		closed = stored != nil
		return err
	})
	return closed, err
}

// putPrepared writes changes, and the update time, over the stored execution while it is still the Prepared
// record read (same revision), after allowed admits the write; nil when it no longer is. The stored body is
// parsed once: its state and revision are read from it, and the write spreads changes over it.
func (r *AgentCoreRunner) putPrepared(ctx context.Context, record *cstore.RuntimeExecution, allowed func() error,
	changes *jsjson.Object) (json.RawMessage, error) {
	raw, err := r.store.Get(ctx, executions, record.ID)
	if err != nil || raw == nil {
		return nil, err
	}
	value, err := jsjson.ParseBytes(raw)
	current, ok := value.(*jsjson.Object)
	if err != nil || !ok {
		return nil, fail(domain.InternalError)
	}
	state, _ := current.String("state")
	revision, _ := current.Number("revision")
	if state != string(cstore.Prepared) || revision != record.Revision {
		return nil, nil
	}
	if allowed != nil {
		if err := allowed(); err != nil {
			return nil, err
		}
	}
	next := current.Clone()
	for _, key := range changes.Keys() {
		change, _ := changes.Get(key)
		next.Set(key, change)
	}
	next.Set("updatedAt", r.now())
	return r.store.Put(ctx, executions, jsjson.MustStringify(next), int64(revision))
}

func sameText(a, b *string) bool { return (a == nil) == (b == nil) && (a == nil || *a == *b) }

func (r *AgentCoreRunner) saveRecord(ctx context.Context, record *cstore.RuntimeExecution, changes *jsjson.Object) (*cstore.RuntimeExecution, error) {
	var saved *cstore.RuntimeExecution
	err := r.store.Atomic(ctx, func(ctx context.Context) error {
		raw, err := r.store.Require(ctx, executions, record.ID)
		if err != nil {
			return err
		}
		current, err := decodeExecution(raw)
		if err != nil {
			return err
		}
		if current.ProjectID != record.ProjectID || current.ActorID != record.ActorID || !sameText(current.RunID, record.RunID) ||
			current.Kind != record.Kind || current.RuntimeArn != record.RuntimeArn || current.Qualifier != record.Qualifier ||
			current.ImageRevision != record.ImageRevision || current.SessionID != record.SessionID ||
			current.InputKey != record.InputKey || current.InputDigest != record.InputDigest || current.OutputKey != record.OutputKey {
			return fail(domain.Conflict)
		}
		value, err := jsjson.ParseBytes(raw)
		object, ok := value.(*jsjson.Object)
		if err != nil || !ok {
			return fail(domain.InternalError)
		}
		next := object.Clone()
		for _, key := range changes.Keys() {
			change, _ := changes.Get(key)
			next.Set(key, change)
		}
		next.Set("updatedAt", r.now())
		stored, err := r.store.Put(ctx, executions, jsjson.MustStringify(next), int64(current.Revision))
		if err != nil {
			return err
		}
		saved, err = decodeExecution(stored)
		return err
	})
	if err != nil {
		return nil, err
	}
	return saved, nil
}

// orNull is a JSON value of a number, null when there is none.
func orNull[T int64 | float64](value *T) any {
	if value == nil {
		return nil
	}
	return float64(*value)
}

// observationOf is the runtime's observation of the record's execution: one for another execution, session,
// input or image is a conflict, and so is an ended state without a confirmed termination and upload.
func observationOf(reply Reply, record *cstore.RuntimeExecution) (*rt.RuntimeObservation, error) {
	observed := reply.Observation
	if observed == nil {
		return nil, fail(domain.ProviderUnavailable)
	}
	if observed.WorkID != record.ID || observed.SessionID != record.SessionID || observed.InputDigest != record.InputDigest ||
		observed.Revision != record.ImageRevision {
		return nil, fail(domain.Conflict)
	}
	switch observed.State {
	case rt.Succeeded, rt.RuntimeObservationStateFailed, rt.RuntimeObservationStateCancelled:
		if !observed.Terminated || observed.Upload == nil {
			return nil, fail(domain.Conflict)
		}
	}
	return observed, nil
}

// command is the exact status or cancel control of the record's execution.
func command(record *cstore.RuntimeExecution, operation rt.RuntimeControlOperation) rt.RuntimeControl {
	id, digest := record.ID, record.InputDigest
	return rt.RuntimeControl{Version: 1, Operation: operation, WorkID: &id, InputDigest: &digest, ExpectedRevision: record.ImageRevision}
}

// stallOrder is the order to stop the execution's model process as stalled, if it stayed quiet for the pinned
// stall time.
func stallOrder(record *cstore.RuntimeExecution) rt.RuntimeControl {
	control := command(record, rt.Stall)
	quiet := int64(record.StallMS)
	control.QuietMS = &quiet
	return control
}

// unanswered is the unanswered time with one more failed read, sent at readAt: the read itself, and the pause
// since the previous failed read when that was one step's pause between reads (see ReadPauseMS).
func (r *AgentCoreRunner) unanswered(record *cstore.RuntimeExecution, readAt int64) cstore.RuntimeExecutionUnanswered {
	at := float64(r.now())
	read := float64(readAt)
	prior, known := record.Unanswered.Get()
	pause := math.Inf(1)
	if known {
		pause = read - prior.At
	}
	ms := prior.MS + math.Max(0, at-read)
	if pause >= 0 && pause <= ReadPauseMS {
		ms += pause
	}
	return cstore.RuntimeExecutionUnanswered{MS: ms, At: at}
}

func digestOf(body []byte) string {
	sum := sha256.Sum256(body)
	return hex.EncodeToString(sum[:])
}

// result is the record's canonical output, nil while there is none. Object existence alone is not success: the
// output must be the record's job's, on its image, terminated, of its kind of work, and the bytes the runtime
// reported uploading.
func (r *AgentCoreRunner) result(ctx context.Context, record *cstore.RuntimeExecution, observed *rt.RuntimeObservation) (*rt.RuntimeOutput, error) {
	if err := identity(record); err != nil {
		return nil, err
	}
	body, err := Abortable(ctx, func(ctx context.Context) ([]byte, error) { return r.artifacts.Result(ctx, record.OutputKey) })
	if err != nil {
		return nil, err
	}
	if body == nil {
		return nil, nil
	}
	if len(body) > rt.OutputMaxBytes {
		return nil, fail(domain.ProviderUnavailable)
	}
	if observed != nil && observed.Upload != nil &&
		(int64(len(body)) != observed.Upload.Bytes || digestOf(body) != observed.Upload.Sha256) {
		return nil, fail(domain.Conflict)
	}
	if !utf8.Valid(body) {
		return nil, fail(domain.Conflict)
	}
	// A UTF-8 decoder drops a leading byte order mark before the text is parsed.
	body = bytes.TrimPrefix(body, []byte("\xEF\xBB\xBF"))
	var output rt.RuntimeOutput
	if rt.Decode("runtimeOutput", body, &output) != nil {
		return nil, fail(domain.Conflict)
	}
	if output.WorkID != record.ID || output.InputDigest != record.InputDigest || output.Revision != record.ImageRevision ||
		!output.Terminated {
		return nil, fail(domain.Conflict)
	}
	if result := output.Result; result != nil {
		var kind bool
		switch record.Kind {
		case cstore.Perform:
			kind = result.Candidate != nil
		case cstore.Assess:
			kind = result.Review != nil
		default:
			kind = result.Checks != nil && result.Candidate == nil
		}
		if !kind {
			return nil, fail(domain.Conflict)
		}
	}
	return &output, nil
}

// observed records what the runtime reported of the attempt's execution. The reported step is display only:
// it is kept while the execution runs and cleared once it ends.
func (r *AgentCoreRunner) observed(ctx context.Context, attempt *Attempt, observed *rt.RuntimeObservation) error {
	attempt.Observed = observed
	attempt.Terminated = attempt.Terminated || observed.Terminated
	record := attempt.Record
	if observed.StartedAt != nil && record.StartedAt != nil && float64(*observed.StartedAt) != *record.StartedAt {
		return fail(domain.Conflict)
	}
	if observed.Terminated {
		r.confirm(record.ID)
	}
	startedAt := record.StartedAt
	if observed.StartedAt != nil {
		value := float64(*observed.StartedAt)
		startedAt = &value
	}
	state := cstore.RuntimeExecutionStateRunning
	switch {
	case observed.State == rt.RuntimeObservationStateUnknown:
		state = cstore.RuntimeExecutionStateUnknown
	case startedAt == nil:
		state = cstore.RuntimeExecutionStateSent
	}
	var phase *string
	if state == cstore.RuntimeExecutionStateRunning && !observed.Terminated {
		if reported, ok := observed.Phase.Get(); ok {
			value := string(reported)
			phase = &value
		} else if kept, ok := record.Phase.Get(); ok {
			value := string(kept)
			phase = &value
		}
	}
	var recorded *string
	if kept, ok := record.Phase.Get(); ok {
		value := string(kept)
		recorded = &value
	}
	_, unanswered := record.Unanswered.Get()
	if record.State == state && record.Terminated == attempt.Terminated && sameNumber(record.StartedAt, startedAt) &&
		sameText(recorded, phase) && !unanswered {
		return nil
	}
	activeMS := orNull(record.ActiveMS)
	if observed.StartedAt != nil || observed.Terminated {
		activeMS = float64(observed.ActiveMS)
	}
	completedAt := orNull(record.CompletedAt)
	if observed.CompletedAt != nil {
		completedAt = float64(*observed.CompletedAt)
	}
	var phaseValue any
	if phase != nil {
		phaseValue = *phase
	}
	saved, err := r.save(ctx, record, jsjson.Obj("state", string(state), "terminated", attempt.Terminated, "activeMs", activeMS,
		"startedAt", orNull(startedAt), "completedAt", completedAt, "phase", phaseValue,
		// An answer ends the span of unanswered reads.
		"unanswered", nil))
	if err != nil {
		return err
	}
	attempt.Record = saved
	return nil
}

func sameNumber(a, b *float64) bool { return (a == nil) == (b == nil) && (a == nil || *a == *b) }

// complete records the attempt's collected output as its execution's end.
func (r *AgentCoreRunner) complete(ctx context.Context, attempt *Attempt, output *rt.RuntimeOutput) error {
	attempt.Output = output
	attempt.Terminated = true
	r.ended(attempt.ID)
	state := cstore.Finished
	if output.Error != nil && *output.Error == rt.RuntimeErrorOutcomeUnknown {
		state = cstore.RuntimeExecutionStateUnknown
	}
	record := attempt.Record
	startedAt, completedAt := orNull(record.StartedAt), orNull(record.CompletedAt)
	if attempt.Observed != nil && attempt.Observed.StartedAt != nil {
		startedAt = float64(*attempt.Observed.StartedAt)
	}
	if attempt.Observed != nil && attempt.Observed.CompletedAt != nil {
		completedAt = float64(*attempt.Observed.CompletedAt)
	}
	saved, err := r.save(ctx, record, jsjson.Obj("phase", nil, "state", string(state), "terminated", true, "collected", true,
		"activeMs", float64(output.ActiveMS), "startedAt", startedAt, "completedAt", completedAt))
	if err != nil {
		return err
	}
	attempt.Record = saved
	return nil
}

// collect reads the attempt's output and records its end; false while there is none.
func (r *AgentCoreRunner) collect(ctx context.Context, attempt *Attempt) (bool, error) {
	output, err := r.result(ctx, attempt.Record, attempt.Observed)
	if err != nil || output == nil {
		return false, err
	}
	if err := r.complete(ctx, attempt, output); err != nil {
		return false, err
	}
	return true, nil
}

// cleanup ends the attempt within ctx, one deadline that covers cancellation, result reconciliation and stop;
// stop never proves cleanup. A started execution without an output is cancelled exactly and given the rest of
// the deadline to upload its result; one whose end stays unconfirmed is recorded unknown and keeps its place.
// stopSession false leaves the session running, for a session another execution uses or may use.
func (r *AgentCoreRunner) cleanup(ctx context.Context, attempt *Attempt, stopSession bool) {
	if !attempt.Touched {
		return
	}
	// A lost execution's record is already ended, and nothing of it remains to cancel or collect.
	if attempt.Record != nil && attempt.MayHaveStarted && attempt.Output == nil && !attempt.Lost {
		// A failed read retains the primary failure; exact cancellation follows.
		_, _ = r.collect(ctx, attempt)
		if attempt.Output == nil && !attempt.Terminated && r.sameTarget(attempt.Record) {
			// A cancel or transport acknowledgement is not termination evidence.
			if reply, err := r.invoke(ctx, attempt.SessionID, command(attempt.Record, rt.Cancel)); err == nil {
				if observed, err := observationOf(reply, attempt.Record); err == nil {
					_ = r.observed(ctx, attempt, observed)
				}
			}
		}
		// The runtime may be uploading after confirming termination: its canonical result gets the remaining grace.
		for attempt.Output == nil && ctx.Err() == nil {
			done, err := r.collect(ctx, attempt)
			if done || (err != nil && codeOf(err) == domain.Conflict) {
				break
			}
			if !attempt.Terminated {
				break
			}
			timer := time.NewTimer(r.poll)
			select {
			case <-timer.C:
			case <-ctx.Done():
				timer.Stop()
			}
		}
		if attempt.Output == nil {
			_, _ = r.save(ctx, attempt.Record, jsjson.Obj("state", string(cstore.RuntimeExecutionStateUnknown), "terminated", attempt.Terminated))
			if !attempt.Terminated {
				r.unresolve(attempt.ID)
			}
		}
	} else if attempt.Record != nil && !attempt.MayHaveStarted {
		attempt.Terminated = true
		r.confirm(attempt.ID)
		_, _ = r.save(ctx, attempt.Record, jsjson.Obj("state", string(cstore.Finished), "terminated", true, "activeMs", float64(0)))
	}
	if stopSession && (attempt.Record == nil || r.sameTarget(attempt.Record)) && ctx.Err() == nil {
		r.stopSession(ctx, attempt.SessionID, attempt.ID)
	}
}

// fresh is a new cleanup deadline of the termination grace, with ctx's values.
func (r *AgentCoreRunner) fresh(ctx context.Context) (context.Context, context.CancelFunc) {
	return bounded(ctx, r.termination)
}

// isFollowFatal reports whether err is a failure following the execution again would not overcome.
func isFollowFatal(err error) bool {
	var public *domain.Error
	if !errors.As(err, &public) {
		return false
	}
	for _, code := range FollowFatal {
		if public.Code == code {
			return true
		}
	}
	return false
}

// refusedOnRevision reports whether err is a session's outright refusal of an exact control for another image
// revision: a release replaced the session that ran the execution, which ended with it.
func refusedOnRevision(err error) bool {
	var refused *TransportFailure
	return errors.As(err, &refused) && refused.RejectionConfirmed && refused.Code == domain.NotReady
}
