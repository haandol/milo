package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/haandol/milo/server/internal/api/platform/storage"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Managed runner admission and frozen work.

func TestProbeFinishesBeforeChargingAndTheRefreshedAllowanceIsFrozenWithoutChangingTheInput(t *testing.T) {
	f := newRunnerFixture(t)
	hold := make(chan struct{})
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Probe {
			<-hold
		}
		return f.protocol.normal(call)
	})
	input := fixtureWork("change", 60_000)
	steps := newLifecycle(12_345, nil)
	done := async(func() (*WorkResult, error) { return f.runner.Perform(background(), input, steps.value) })
	eventually(t, func() bool { return len(f.protocol.operations()) == 1 })
	if steps.waits() != 1 || len(steps.startedIDs()) != 0 || f.artifacts.prepared() != 0 {
		t.Fatalf("before the probe answered: waited %d, started %v, prepared %d", steps.waits(), steps.startedIDs(), f.artifacts.prepared())
	}
	close(hold)
	result := wait(t, done)
	if result.err != nil || result.value.Candidate.Kind != "change" {
		t.Fatalf("result = %+v", result)
	}
	if len(steps.startedIDs()) != 1 {
		t.Fatalf("started = %v", steps.startedIDs())
	}
	work, _ := f.artifacts.received()[0].Object("work")
	if remaining, _ := work.Number("remainingMs"); remaining != 12_345 {
		t.Fatalf("frozen allowance = %v", remaining)
	}
	if remaining, _ := input.Number("remainingMs"); remaining != 60_000 {
		t.Fatalf("the caller's input changed to %v", remaining)
	}
}

func tokensOf(n float64) *float64 { return &n }

// The tokens left in the caller's allowance, answered right after the start, travel with the frozen work for its
// model gateway; without an answer the work carries no token limit.
func TestTheTokensLeftInTheAllowanceAreFrozenWithTheWork(t *testing.T) {
	for _, c := range []struct {
		name   string
		tokens *float64
		want   any
	}{
		{"left", tokensOf(777), 777.0},
		{"overspent", tokensOf(-5), 0.0},
		{"unknown", nil, nil},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := newRunnerFixture(t)
			steps := newLifecycle(12_345, nil)
			steps.value.Tokens = func(context.Context) (*float64, error) { return c.tokens, nil }
			result := wait(t, async(func() (*WorkResult, error) {
				return f.runner.Perform(background(), fixtureWork("change", 60_000), steps.value)
			}))
			if result.err != nil {
				t.Fatalf("result = %+v", result)
			}
			work, _ := f.artifacts.received()[0].Object("work")
			if got, _ := work.Get("remainingTokens"); got != c.want {
				t.Fatalf("frozen tokens = %v, want %v", got, c.want)
			}
		})
	}
}

func TestReadinessFailuresRefuseBeforeCharging(t *testing.T) {
	for _, condition := range []string{"error", "model", "codex", "ontology"} {
		t.Run(condition, func(t *testing.T) {
			f := newRunnerFixture(t)
			probe := fixtureProbe()
			input := fixtureWork("change", 60_000)
			switch condition {
			case "error":
				code := rt.RuntimeErrorNotReady
				probe.Error = &code
			case "model":
				workRun(input).Set("model", "a-different-model")
			case "codex":
				probe.Readiness.Codex = ref("codex-cli 0.1.0")
			case "ontology":
				probe.Readiness.OntologyWriter = ref("0.10.0")
			}
			f.protocol.setHandler(func(invocation) (Reply, error) { return Reply{Probe: probe}, nil })
			f.protocol.stopFailure = errors.New("raw-provider-secret")
			steps := newLifecycle(1000, nil)
			_, err := f.runner.Perform(background(), input, steps.value)
			if codeOf(err) == "" {
				t.Fatalf("failure = %v, want a public failure", err)
			}
			if len(steps.startedIDs()) != 0 || f.artifacts.prepared() != 0 || len(f.records()) != 0 {
				t.Fatal("work was charged or prepared")
			}
		})
	}
}

func TestInitialAuthorizationDenialMakesNoTransportCalls(t *testing.T) {
	f := newRunnerFixture(t)
	f.authority.set(func(context.Context, Scope) error { return domain.NewError(domain.Forbidden) })
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, err, domain.Forbidden)
	if len(f.protocol.operations()) != 0 || len(f.protocol.stopped()) != 0 {
		t.Fatalf("calls = %v, stops = %v", f.protocol.operations(), f.protocol.stopped())
	}
}

func TestAnUnsupportedRefreshedBudgetIsRefusedBeforePreparationOrStart(t *testing.T) {
	f := newRunnerFixture(t)
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(MaxActiveMS+1, nil).value)
	wantCode(t, err, domain.NotReady)
	if f.artifacts.prepared() != 0 || f.protocol.startCount() != 0 {
		t.Fatal("over-capacity work was prepared or started")
	}
}

func TestOverCapacityWorkIsRefusedAfterWaitingWithoutProbeOrStart(t *testing.T) {
	f := newRunnerFixture(t)
	steps := newLifecycle(MaxActiveMS+1, nil)
	_, err := f.runner.Perform(background(), fixtureWork("change", MaxActiveMS+1), steps.value)
	wantCode(t, err, domain.NotReady)
	// The caller undoes its round reservation when it is told the work waits; nothing more is reported.
	if steps.waits() != 1 || len(steps.startedIDs()) != 0 || len(f.protocol.operations()) != 0 || f.artifacts.prepared() != 0 {
		t.Fatalf("waited %d, started %v, calls %v", steps.waits(), steps.startedIDs(), f.protocol.operations())
	}
}

func TestExactSHA1AndSHA256SourceIdentitiesAreAccepted(t *testing.T) {
	for _, length := range []int{40, 41, 63, 64} {
		input := fixtureWork("change", 60_000)
		sha := strings.Repeat("a", length)
		workRun(input).Set("sourceSha", sha)
		snapshot, _ := input.Object("snapshot")
		snapshot.Set("sha", sha)
		_, _, err := parseInput(jsjson.Obj("kind", "perform", "work", input))
		if (err == nil) != (length == 40 || length == 64) {
			t.Fatalf("length %d: %v", length, err)
		}
	}
}

func TestAuthorizationIsCheckedAgainAfterTheDurableIntentAndADenialSendsNoStart(t *testing.T) {
	f := newRunnerFixture(t)
	f.authority.set(func(ctx context.Context, _ Scope) error {
		records, _ := f.runner.records(context.Background(), nil)
		for _, record := range records {
			if record.State == cstore.RuntimeExecutionStateSent {
				return domain.NewError(domain.Forbidden)
			}
		}
		return nil
	})
	f.protocol.stopFailure = errors.New("stop also failed")
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, err, domain.Forbidden)
	record := f.record()
	if f.protocol.startCount() != 0 || record.State != cstore.Finished || !record.Terminated || record.ActiveMS == nil || *record.ActiveMS != 0 {
		t.Fatalf("starts %d, record %s", f.protocol.startCount(), show(record))
	}
}

func TestTheExactJobAndTargetIdentityIsRecordedBeforeStartAndNoCapabilityIs(t *testing.T) {
	f := newRunnerFixture(t)
	var before cstore.RuntimeExecution
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.PurpleStart {
			records, _ := f.runner.records(context.Background(), nil)
			before = records[0]
			if before.State != cstore.RuntimeExecutionStateSent || before.SessionID != call.sessionID ||
				before.InputDigest != call.control.Input.Sha256 || before.ImageRevision != imageRevision ||
				before.RuntimeArn != f.protocol.Target().ARN {
				t.Errorf("record at start = %s", show(before))
			}
		}
		return f.protocol.normal(call)
	})
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil); err != nil {
		t.Fatal(err)
	}
	record := f.record()
	if record.State != cstore.Finished || !record.Terminated || *record.ActiveMS != 25 || *record.StartedAt != 10 || *record.CompletedAt != 35 {
		t.Fatalf("record = %s", show(record))
	}
	text := string(jsjson.MustStringify(f.rawRecords()[0]))
	for _, forbidden := range []string{"https://", "secret-input-grant", "secret-output-policy", "Policy", "expiresAt"} {
		if strings.Contains(text, forbidden) {
			t.Fatalf("the record keeps %q: %s", forbidden, text)
		}
	}
}

// The reported execution step.

func TestTheReportedStepIsKeptForDisplayWhileRunningAndClearedOnceEnded(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	done := async(func() (*WorkResult, error) { return f.runner.Perform(background(), fixtureWork("change", 60_000), nil) })
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	id := f.protocol.startIDs()[0]
	phaseOf := func() string {
		records := f.records()
		phase, _ := records[0].Phase.Get()
		return string(records[0].State) + "/" + string(phase)
	}
	f.protocol.setState(id, func(state *rt.RuntimeObservation) {
		state.Phase = rt.Nullable[rt.RuntimeObservationPhase]{Present: true, Value: rt.Checking}
	})
	eventually(t, func() bool { return phaseOf() == "running/checking" })
	f.protocol.setState(id, func(state *rt.RuntimeObservation) {
		state.Phase = rt.Nullable[rt.RuntimeObservationPhase]{Present: true, Value: rt.RuntimeObservationPhaseEvaluating}
	})
	eventually(t, func() bool { return phaseOf() == "running/evaluating" })
	if _, err := f.protocol.complete(id, nil, true); err != nil {
		t.Fatal(err)
	}
	if result := wait(t, done); result.err != nil || result.value.Candidate.Kind != "change" {
		t.Fatalf("result = %+v", result)
	}
	record := f.record()
	if record.State != cstore.Finished || !record.Phase.Present || !record.Phase.Null {
		t.Fatalf("record = %s", show(f.rawRecords()[0]))
	}
}

// Results, uncertainty and cleanup.

func TestALostStartAndFailingStatusReadsCollectTheOriginalResultWithoutResendingStart(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		switch call.control.Operation {
		case rt.PurpleStart:
			_, _ = f.protocol.normal(call)
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		case rt.Status:
			return Reply{}, domain.NewError(domain.NotFound)
		}
		return f.protocol.normal(call)
	})
	reads := 0
	f.artifacts.result = func(_ context.Context, key string) ([]byte, error) {
		if reads++; reads == 3 {
			_, _ = f.protocol.complete(f.protocol.startIDs()[0], nil, true)
		}
		return f.artifacts.output(key), nil
	}
	result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	if err != nil || result.Candidate.Kind != "change" {
		t.Fatalf("result = %v, %v", result, err)
	}
	if f.protocol.count(rt.PurpleStart) != 1 || f.protocol.count(rt.Cancel) != 0 {
		t.Fatalf("calls = %v", f.protocol.operations())
	}
	record := f.record()
	if record.State != cstore.Finished || !record.Terminated || *record.ActiveMS != 25 || record.StartedAt != nil {
		t.Fatalf("record = %s", show(record))
	}
}

func TestAnUploadAfterTerminationIsAwaitedWithoutCancellingOrStoppingTheSessionEarly(t *testing.T) {
	f := newRunnerFixture(t)
	var output []byte
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		reply, err := f.protocol.normal(call)
		if call.control.Operation == rt.PurpleStart {
			key := objectKey(call.workID(), "output")
			output = f.artifacts.output(key)
			f.artifacts.setOutput(key, nil)
			f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) {
				state.State, state.Upload = rt.RuntimeObservationStateRunning, nil
			})
			state, _ := f.protocol.state(call.workID())
			return Reply{Observation: &state}, nil
		}
		return reply, err
	})
	reads := 0
	f.artifacts.result = func(context.Context, string) ([]byte, error) {
		reads++
		if len(f.protocol.stopped()) != 0 {
			t.Error("the session was stopped before its output was read")
		}
		if reads >= 3 {
			return output, nil
		}
		return nil, nil
	}
	if _, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil); err != nil {
		t.Fatal(err)
	}
	if f.protocol.count(rt.Cancel) != 0 || len(f.protocol.stopped()) != 1 {
		t.Fatalf("calls = %v, stops = %v", f.protocol.operations(), f.protocol.stopped())
	}
}

func TestAFailedStopErasesNeitherAVerifiedResultNorAKnownRejection(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.stopFailure = errors.New("raw-stop-error")
	if result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil); err != nil || result.Candidate.Kind != "change" {
		t.Fatalf("result = %v, %v", result, err)
	}
	rejected := newRunnerFixture(t)
	rejected.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.PurpleStart {
			return Reply{}, &TransportFailure{Code: domain.NotReady, RejectionConfirmed: true}
		}
		return rejected.protocol.normal(call)
	})
	rejected.protocol.stopFailure = errors.New("raw-stop-error")
	_, err := rejected.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, err, domain.NotReady)
	record := rejected.record()
	if !record.Terminated || *record.ActiveMS != 0 || rejected.protocol.count(rt.Cancel) != 0 {
		t.Fatalf("record = %s, calls = %v", show(record), rejected.protocol.operations())
	}
}

func TestAPrimaryPermissionFailureIsKeptWithoutClaimingAnUnknownCleanupWasSafe(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		switch call.control.Operation {
		case rt.PurpleStart:
			reply, err := f.protocol.normal(call)
			f.authority.set(func(context.Context, Scope) error { return domain.NewError(domain.Forbidden) })
			return reply, err
		case rt.Cancel:
			return Reply{}, domain.NewError(domain.ProviderUnavailable)
		}
		return f.protocol.normal(call)
	})
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantClientFailure(t, err, domain.Forbidden)
	var public *domain.Error
	if !errors.As(err, &public) {
		t.Fatal("no public failure")
	}
	if record := f.record(); record.State != cstore.RuntimeExecutionStateUnknown || record.Terminated {
		t.Fatalf("record = %s", show(record))
	}
}

const modelCallsJSON = `[{"model": "fixture-model", "startedAt": 1, "durationMs": 2, "inputTokens": 3, "outputTokens": 4,
	"input": [{"role": "user", "parts": [{"type": "text", "length": 18}]}], "output": [],
	"failed": false}]`

func modelCalls(t *testing.T) ([]any, []rt.ModelCall) {
	t.Helper()
	value, err := jsjson.Parse(modelCallsJSON)
	if err != nil {
		t.Fatal(err)
	}
	var calls []rt.ModelCall
	if err := json.Unmarshal([]byte(modelCallsJSON), &calls); err != nil {
		t.Fatal(err)
	}
	return value.([]any), calls
}

func TestTheModelCallsOfEveryOutputAreReportedAndTheAnswerStaysAsBefore(t *testing.T) {
	f := newRunnerFixture(t)
	written, calls := modelCalls(t)
	ending := jsjson.Obj("result", nil, "error", "tool_unavailable", "modelCalls", written)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		reply, err := f.protocol.normal(call)
		if call.control.Operation == rt.PurpleStart {
			if _, err := f.protocol.complete(call.workID(), ending, true); err != nil {
				return Reply{}, err
			}
			state, _ := f.protocol.state(call.workID())
			return Reply{Observation: &state}, nil
		}
		return reply, err
	})
	// A round that ended without a result fails the call with its error, after reporting its calls.
	failed := newLifecycle(60_000, nil)
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), failed.value)
	wantCode(t, err, domain.ToolUnavailable)
	want := []ModelCallRound{{WorkID: failed.startedIDs()[0], Calls: calls, Interrupted: true}}
	if !reflect.DeepEqual(failed.reported(), want) {
		t.Fatalf("reported = %+v, want %+v", failed.reported(), want)
	}
	// A pull request review reports its calls with its answer.
	ending = jsjson.Obj("modelCalls", written)
	reviewed := newLifecycle(60_000, nil)
	review, err := f.runner.Assess(background(), fixtureReview(ref("run")), reviewed.value)
	if err != nil {
		t.Fatal(err)
	}
	if len(reviewed.reported()) != 1 || reviewed.reported()[0].Model == nil || *reviewed.reported()[0].Model != review.Model ||
		!reflect.DeepEqual(reviewed.reported()[0].Calls, calls) || reviewed.reported()[0].Interrupted {
		t.Fatalf("reported = %+v", reviewed.reported())
	}
	// A failing reporter never changes the answer.
	throwing := newLifecycle(60_000, nil)
	throwing.value.ModelCalls = func(ModelCallRound) { panic("trace unavailable") }
	if result, err := f.runner.Perform(background(), fixtureWork("change", 60_000), throwing.value); err != nil || result.Candidate.Kind != "change" {
		t.Fatalf("result = %v, %v", result, err)
	}
}

func TestIncompleteBaselineWorkIsReturnedButAnAssessmentErrorIsNeverASuccessfulClassification(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		reply, err := f.protocol.normal(call)
		if call.control.Operation == rt.PurpleStart {
			if _, err := f.protocol.complete(call.workID(), jsjson.Obj("error", "budget_exhausted"), true); err != nil {
				return Reply{}, err
			}
			state, _ := f.protocol.state(call.workID())
			return Reply{Observation: &state}, nil
		}
		return reply, err
	})
	result, err := f.runner.Perform(background(), fixtureWork("baseline", 60_000), nil)
	if err != nil || result.Interrupted == nil || !*result.Interrupted || result.Candidate.Kind != "baseline" {
		t.Fatalf("result = %v, %v", result, err)
	}
	_, err = f.runner.Assess(background(), fixtureReview(nil), nil)
	wantCode(t, err, domain.BudgetExhausted)
}

func TestTheAdvertisedUploadDigestAndSizeAreCheckedBeforeAResultIsReturned(t *testing.T) {
	for name, forge := range map[string]func(*rt.RuntimeObservationUpload){
		"digest": func(upload *rt.RuntimeObservationUpload) { upload.Sha256 = strings.Repeat("f", 64) },
		"size":   func(upload *rt.RuntimeObservationUpload) { upload.Bytes++ },
	} {
		t.Run(name, func(t *testing.T) {
			f := newRunnerFixture(t)
			f.protocol.setHandler(func(call invocation) (Reply, error) {
				reply, err := f.protocol.normal(call)
				if call.control.Operation == rt.PurpleStart {
					f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) { forge(state.Upload) })
					state, _ := f.protocol.state(call.workID())
					return Reply{Observation: &state}, nil
				}
				return reply, err
			})
			_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
			wantClientFailure(t, err, domain.Conflict)
		})
	}
}

// An object at the record's output key is no result by being there: one of another job, input or image, one that
// does not say its work ended, ends no execution.
func TestAForgedOutputObjectIsNeverAResult(t *testing.T) {
	for _, c := range []struct {
		name    string
		changes []any
	}{
		{"of another work", []any{"workId", "other-work"}},
		{"of another input", []any{"inputDigest", strings.Repeat("e", 64)}},
		{"of another image", []any{"revision", strings.Repeat("b", 40)}},
		{"of work that did not end", []any{"terminated", false}},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := newRunnerFixture(t)
			record := liveWork()
			f.put(record)
			f.setOutputOf(record, c.changes...)
			_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), newLifecycle(60_000, nil).attach("live-work"))
			wantClientFailure(t, err, domain.Conflict)
			if stored := f.record(); stored.State == cstore.Finished {
				t.Fatalf("record = %s", show(stored))
			}
		})
	}
}

func TestTheCallersAllowanceIsEnforcedAndAnInterruptedCandidateKeptAfterDeadlineCleanup(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	result, err := f.runner.Perform(background(), fixtureWork("baseline", 300), nil)
	if err != nil || result.Interrupted == nil || !*result.Interrupted || result.Candidate.Kind != "baseline" {
		t.Fatalf("result = %v, %v", result, err)
	}
	record := f.record()
	if f.protocol.count(rt.Cancel) != 1 || !record.Terminated || *record.ActiveMS != 25 {
		t.Fatalf("calls = %v, record = %s", f.protocol.operations(), show(record))
	}
}

// Turning the stall judgement off leaves the allowance as the bound of quiet work.
func TestTheAllowanceStillEndsQuietWorkWhoseStallJudgementIsOff(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	quiet := int64(900_000)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Status {
			f.protocol.setState(call.workID(), func(state *rt.RuntimeObservation) { state.QuietMS = &quiet })
		}
		return f.protocol.normal(call)
	})
	result, err := f.runner.Perform(background(), pinnedStall(fixtureWork("change", 300), 0), nil)
	if err != nil || result.Interrupted == nil || !*result.Interrupted || (result.Stalled != nil && *result.Stalled) {
		t.Fatalf("result = %+v, %v", result, err)
	}
	if record := f.record(); f.protocol.count(rt.Cancel) != 1 || f.protocol.count(rt.Stall) != 0 || !record.Terminated {
		t.Fatalf("calls = %v, record = %s", f.protocol.operations(), show(record))
	}
}

func TestAHungCancelIsBoundedByOneCleanupGraceAndLeavesTheEndUnknownRatherThanTrustingStop(t *testing.T) {
	f := newRunnerFixture(t)
	f.runner.termination = 300 * time.Millisecond
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.Cancel {
			<-call.ctx.Done()
			return Reply{}, domain.NewError(domain.Cancelled)
		}
		return f.protocol.normal(call)
	})
	ctx, abort := context.WithCancel(context.Background())
	done := async(func() (*WorkResult, error) { return f.runner.Perform(ctx, fixtureWork("change", 60_000), nil) })
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	abort()
	result := wait(t, done)
	wantClientFailure(t, result.err, domain.Cancelled)
	record := f.record()
	if record.Terminated || record.State != cstore.RuntimeExecutionStateUnknown || len(f.protocol.stopped()) != 0 {
		t.Fatalf("record = %s, stops = %v", show(record), f.protocol.stopped())
	}
}

func TestAReportedUnknownOutcomeIsNotDemotedIntoAnIncompleteSuccess(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		reply, err := f.protocol.normal(call)
		if call.control.Operation == rt.PurpleStart {
			if _, err := f.protocol.complete(call.workID(), jsjson.Obj("error", "outcome_unknown"), true); err != nil {
				return Reply{}, err
			}
			state, _ := f.protocol.state(call.workID())
			return Reply{Observation: &state}, nil
		}
		return reply, err
	})
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, err, domain.OutcomeUnknown)
	if record := f.record(); record.State != cstore.RuntimeExecutionStateUnknown {
		t.Fatalf("record = %s", show(record))
	}
}

// Shared slots, closing races and replacement recovery.

func TestToolReadinessIsReportedWhileBothSlotsAreTakenWithoutAdmittingAThirdJob(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	work := async(func() (*WorkResult, error) { return f.runner.Perform(background(), fixtureWork("change", 60_000), nil) })
	review := async(func() (*rt.RuntimeReviewResult, error) { return f.runner.Assess(background(), fixtureReview(nil), nil) })
	eventually(t, func() bool { return f.protocol.startCount() == 2 })
	readiness, _ := f.runner.Readiness(background())
	if !readiness.Runtime || !readiness.ModelConfigured {
		t.Fatalf("readiness = %+v", readiness)
	}
	if f.protocol.startCount() != 2 || len(f.records()) != 2 {
		t.Fatal("a third job was admitted")
	}
	_ = f.runner.Close()
	wait(t, work)
	wait(t, review)
}

func TestTwoPermitsAreSharedBetweenPerformAndAssessAndCloseEndsQueuedAdmissionBeforeItStarts(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	first := async(func() (*WorkResult, error) { return f.runner.Perform(background(), fixtureWork("change", 60_000), nil) })
	second := async(func() (*rt.RuntimeReviewResult, error) { return f.runner.Assess(background(), fixtureReview(nil), nil) })
	eventually(t, func() bool { return f.protocol.startCount() == 2 })
	queued := newLifecycle(60_000, nil)
	third := async(func() (*WorkResult, error) {
		return f.runner.Perform(background(), fixtureWork("change", 60_000), queued.value)
	})
	eventually(t, func() bool { return queued.waits() == 1 })
	time.Sleep(20 * time.Millisecond)
	_ = f.runner.Close()
	wait(t, first)
	wait(t, second)
	wait(t, third)
	if f.protocol.startCount() != 2 || len(queued.startedIDs()) != 0 {
		t.Fatalf("starts = %d, queued started = %v", f.protocol.startCount(), queued.startedIDs())
	}
	_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, err, domain.NotReady)
}

func TestNothingIsDispatchedOnceCloseWinsARaceWithArtifactPreparation(t *testing.T) {
	f := newRunnerFixture(t)
	release := make(chan struct{})
	preparing := make(chan struct{}, 1)
	f.artifacts.prepare = func(_ context.Context, id string, body []byte) (*storage.Prepared, error) {
		preparing <- struct{}{}
		<-release
		return f.artifacts.prepareNormally(id, body)
	}
	done := async(func() (*WorkResult, error) { return f.runner.Perform(background(), fixtureWork("change", 60_000), nil) })
	<-preparing
	_ = f.runner.Close()
	close(release)
	wantCode(t, wait(t, done).err, domain.Cancelled)
	time.Sleep(20 * time.Millisecond)
	if f.protocol.startCount() != 0 || len(f.records()) != 0 {
		t.Fatal("work was dispatched after close")
	}
}

func TestUncertainReviewSlotsWithoutRunsStayTakenAndAreReconstructedAfterARestart(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		switch call.control.Operation {
		case rt.Probe:
			return Reply{Probe: fixtureProbe()}, nil
		case rt.PurpleStart:
			_, _ = f.protocol.normal(call)
		case rt.Discard:
			return Reply{}, errors.New("no cached workspace is removed here")
		}
		state, _ := f.protocol.state(call.workID())
		state.State, state.Terminated = rt.RuntimeObservationStateUnknown, false
		code := rt.RuntimeErrorOutcomeUnknown
		state.Error = &code
		return Reply{Observation: &state}, nil
	})
	reviews := []<-chan outcome[*rt.RuntimeReviewResult]{
		async(func() (*rt.RuntimeReviewResult, error) { return f.runner.Assess(background(), fixtureReview(nil), nil) }),
		async(func() (*rt.RuntimeReviewResult, error) { return f.runner.Assess(background(), fixtureReview(nil), nil) }),
	}
	for _, review := range reviews {
		wantCode(t, wait(t, review).err, domain.OutcomeUnknown)
	}
	records := f.records()
	if len(records) != 2 {
		t.Fatalf("records = %d", len(records))
	}
	for _, record := range records {
		if record.RunID != nil || record.Terminated {
			t.Fatalf("record = %s", show(record))
		}
	}
	blocked := async(func() (*rt.RuntimeReviewResult, error) { return f.runner.Assess(background(), fixtureReview(nil), nil) })
	time.Sleep(100 * time.Millisecond)
	if f.protocol.startCount() != 2 {
		t.Fatal("a third review started")
	}
	_ = f.runner.Close()
	wantCode(t, wait(t, blocked).err, domain.Cancelled)
	replacement := f.newRunner(nil)
	if recovered, err := replacement.Recover(background(), nil, nil); err != nil || !reflect.DeepEqual(recovered, Recovery{}) {
		t.Fatalf("recovery = %+v, %v", recovered, err)
	}
	stillBlocked := async(func() (*rt.RuntimeReviewResult, error) {
		return replacement.Assess(background(), fixtureReview(nil), nil)
	})
	time.Sleep(100 * time.Millisecond)
	if f.protocol.startCount() != 2 {
		t.Fatal("a review started on the replacement")
	}
	_ = replacement.Close()
	wantCode(t, wait(t, stillBlocked).err, domain.Cancelled)
}

func TestCanonicalOutputOnTheRecordedImageIsRecoveredWithoutRetargetingOrRestartingIt(t *testing.T) {
	f := newRunnerFixture(t)
	record := savedExecution("old-work", "imageRevision", strings.Repeat("b", 40), "runtimeArn", "local:previous", "qualifier", "previous")
	f.put(record)
	f.setOutputOf(record)
	recovered, err := f.runner.Recover(background(), nil, nil)
	if err != nil || !reflect.DeepEqual(recovered, Recovery{Terminated: true}) {
		t.Fatalf("recovery = %+v, %v", recovered, err)
	}
	stored := f.record()
	if stored.State != cstore.Finished || !stored.Terminated || *stored.ActiveMS != 80 || stored.StartedAt != nil || stored.CompletedAt != nil {
		t.Fatalf("record = %s", show(stored))
	}
	if len(f.protocol.operations()) != 0 || len(f.protocol.stopped()) != 0 || f.artifacts.prepared() != 0 {
		t.Fatal("the runtime was called")
	}
}

func TestAnUnresolvedOldTargetStaysUncertainAndTheNewImageIsNotInvokedForIt(t *testing.T) {
	f := newRunnerFixture(t)
	f.put(savedExecution("old-work", "imageRevision", strings.Repeat("b", 40)))
	recovered, err := f.runner.Recover(background(), nil, nil)
	if err != nil || !reflect.DeepEqual(recovered, Recovery{}) {
		t.Fatalf("recovery = %+v, %v", recovered, err)
	}
	if record := f.record(); len(f.protocol.operations()) != 0 || record.Terminated || record.ActiveMS != nil {
		t.Fatalf("calls = %v, record = %s", f.protocol.operations(), show(record))
	}
}

// Request sessions.

func TestARequestsModifyingRoundsRunInOneSessionAndEveryOtherTaskInItsOwn(t *testing.T) {
	f := newRunnerFixture(t)
	for _, work := range []*jsjson.Object{
		withRequest(fixtureWork("change", 60_000), "request-1"), withRequest(fixtureWork("change", 60_000), "request-1"),
		withRequest(fixtureWork("change", 60_000), "request-2"), fixtureWork("baseline", 60_000),
	} {
		if _, err := f.runner.Perform(background(), work, nil); err != nil {
			t.Fatal(err)
		}
	}
	for range 2 {
		if _, err := f.runner.Assess(background(), fixtureReview(nil), nil); err != nil {
			t.Fatal(err)
		}
	}
	var sessions []string
	for _, id := range f.protocol.startIDs() {
		sessions = append(sessions, f.protocol.startOf(id).sessionID)
	}
	if len(sessions) != 6 {
		t.Fatalf("sessions = %v", sessions)
	}
	first, second, other, baseline, review, again := sessions[0], sessions[1], sessions[2], sessions[3], sessions[4], sessions[5]
	// The same request keeps its session, so the session storage carries its workspace between rounds.
	if second != first || !changeSessionName.MatchString(first) || len(first) < 33 || other == first {
		t.Fatalf("sessions = %v", sessions)
	}
	// Other work and reviews never see a request's cached workspace.
	seen := map[string]bool{first: true, other: true, baseline: true, review: true, again: true}
	if len(seen) != 5 {
		t.Fatalf("sessions = %v", sessions)
	}
	for _, session := range []string{baseline, review, again} {
		if !strings.HasPrefix(session, "milo-work-") {
			t.Fatalf("session = %q", session)
		}
	}
	// The session name derives from identifiers only.
	if strings.Contains(first, "request-1") {
		t.Fatalf("session = %q", first)
	}
}

func TestBuildsRunInTheRequestsSessionAndPlansAndEvaluationsInTheirOwn(t *testing.T) {
	f := newRunnerFixture(t)
	for _, phase := range []string{"plan", "build", "evaluate", "evaluate", ""} {
		work := withRequest(fixtureWork("change", 60_000), "request-1")
		if phase != "" {
			work.Set("phase", phase)
		}
		if _, err := f.runner.Perform(background(), work, nil); err != nil {
			t.Fatal(err)
		}
	}
	var sessions []string
	for _, id := range f.protocol.startIDs() {
		sessions = append(sessions, f.protocol.startOf(id).sessionID)
	}
	plan, build, evaluate, again, round := sessions[0], sessions[1], sessions[2], sessions[3], sessions[4]
	// Every build shares the request's session, a pull request round included.
	if !changeSessionName.MatchString(build) || round != build {
		t.Fatalf("sessions = %v", sessions)
	}
	// The plan and each evaluation have their own session, so neither reaches the request's cached workspace.
	for _, session := range []string{plan, evaluate, again} {
		if !strings.HasPrefix(session, "milo-work-") {
			t.Fatalf("session = %q", session)
		}
	}
	if seen := map[string]bool{plan: true, build: true, evaluate: true, again: true}; len(seen) != 4 {
		t.Fatalf("sessions = %v", sessions)
	}
}

// Removing an ended request's cached workspace.

func TestTheRemovalHookRunsInTheRequestsOwnSessionWhichIsStoppedAfterwards(t *testing.T) {
	f := newRunnerFixture(t)
	var discards []invocation
	hookResult := &rt.HookResult{Hook: "beforeRemove", Status: "failed", DurationMS: 4, Output: "compose: no such service"}
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation != rt.Discard {
			return f.protocol.normal(call)
		}
		discards = append(discards, call)
		return Reply{Discard: &rt.RuntimeDiscard{Version: 1, SessionID: call.sessionID, Revision: imageRevision, Discarded: true,
			Hook: hookResult}}, nil
	})
	hook := jsjson.Obj("script", "docker compose down", "timeoutMs", 30_000)
	answer, err := f.runner.DiscardWorkspace(background(), WorkspaceOwner{ProjectID: "project", RequestID: "request-1"}, hook)
	if err != nil || !answer.Discarded || !reflect.DeepEqual(answer.Hook, hookResult) {
		t.Fatalf("answer = %+v, %v", answer, err)
	}
	if len(discards) != 1 || !changeSessionName.MatchString(discards[0].sessionID) {
		t.Fatalf("discards = %+v", discards)
	}
	sent := string(jsjson.MustStringify(controlValue(discards[0].control)))
	if want := `{"version":1,"operation":"discard","expectedRevision":"` + imageRevision +
		`","hook":{"script":"docker compose down","timeoutMs":30000}}`; sent != want {
		t.Fatalf("control = %s", sent)
	}
	if !slices.Contains(f.protocol.stopped(), discards[0].sessionID) {
		t.Fatalf("stops = %v", f.protocol.stopped())
	}
	// The request's modifying rounds use that same session.
	if _, err := f.runner.Perform(background(), withRequest(fixtureWork("change", 60_000), "request-1"), nil); err != nil {
		t.Fatal(err)
	}
	if session := f.protocol.startOf(f.protocol.startIDs()[0]).sessionID; session != discards[0].sessionID {
		t.Fatalf("round session = %q", session)
	}
}

func TestARemovalIsRefusedWhileAnExecutionOfTheRequestMayStillRunInItsSession(t *testing.T) {
	f := newRunnerFixture(t)
	f.protocol.setAutoComplete(false)
	running := async(func() (*WorkResult, error) {
		return f.runner.Perform(timeout(t, 5*time.Second), withRequest(fixtureWork("change", 60_000), "request-1"), nil)
	})
	eventually(t, func() bool { return f.protocol.startCount() == 1 })
	if _, err := f.runner.DiscardWorkspace(background(), WorkspaceOwner{ProjectID: "project", RequestID: "request-1"}, nil); err == nil {
		t.Fatal("the removal was not refused")
	}
	if f.protocol.count(rt.Discard) != 0 {
		t.Fatal("a discard was sent")
	}
	_, _ = f.protocol.complete(f.protocol.startIDs()[0], nil, true)
	wait(t, running)
}

// Runtime failures before the work starts.

func TestRuntimeFailuresBeforeTheWorkStartsAreInfrastructureFailures(t *testing.T) {
	cases := []struct {
		condition string
		code      domain.Code
	}{
		{"the runtime reports it is not ready", domain.NotReady},
		{"the runtime has another Codex version", domain.ToolUnavailable},
		{"the runtime cannot be reached", domain.ProviderUnavailable},
		{"the start is refused before anything ran", domain.ProviderUnavailable},
		{"the session still holds its finished task", domain.NotReady},
		{"the input grants cannot be prepared", domain.ProviderUnavailable},
	}
	for _, c := range cases {
		t.Run(c.condition, func(t *testing.T) {
			f := newRunnerFixture(t)
			probe := fixtureProbe()
			switch c.condition {
			case "the runtime reports it is not ready":
				code := rt.RuntimeErrorNotReady
				probe.Error = &code
			case "the runtime has another Codex version":
				probe.Readiness.Codex = ref("codex-cli 0.1.0")
			case "the input grants cannot be prepared":
				f.artifacts.prepare = func(context.Context, string, []byte) (*storage.Prepared, error) {
					return nil, domain.NewError(domain.ProviderUnavailable)
				}
			}
			f.protocol.setHandler(func(call invocation) (Reply, error) {
				if call.control.Operation == rt.Probe && c.condition == "the runtime cannot be reached" {
					return Reply{}, &TransportFailure{Code: domain.ProviderUnavailable}
				}
				if call.control.Operation == rt.PurpleStart && c.condition == "the start is refused before anything ran" {
					return Reply{}, &TransportFailure{Code: domain.ProviderUnavailable, RejectionConfirmed: true}
				}
				if call.control.Operation == rt.PurpleStart && c.condition == "the session still holds its finished task" {
					return Reply{}, &TransportFailure{Code: domain.Conflict, RejectionConfirmed: true}
				}
				if call.control.Operation == rt.Probe {
					return Reply{Probe: probe}, nil
				}
				return f.protocol.normal(call)
			})
			_, err := f.runner.Perform(background(), fixtureWork("change", 60_000), nil)
			if !IsInfrastructureFailure(err) {
				t.Fatalf("failure = %v, want an infrastructure failure", err)
			}
			wantCode(t, err, c.code)
		})
	}
}

// A request's rounds share a session, whose compute keeps its finished task until a stop. AgentCore processes one
// stop per token, so each round's stop must be its own for the next round to start.
func TestARequestsNextRoundStartsAfterALostStopOfItsSession(t *testing.T) {
	f := newRunnerFixture(t)
	var mu sync.Mutex
	held, processed, loseNext := false, map[string]bool{}, false
	f.protocol.onStop = func(_, use string) {
		mu.Lock()
		defer mu.Unlock()
		if loseNext {
			loseNext = false
			return
		}
		if !processed[use] {
			processed[use], held = true, false
		}
	}
	f.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.PurpleStart {
			mu.Lock()
			refused := held
			held = true
			mu.Unlock()
			if refused {
				return Reply{}, &TransportFailure{Code: domain.Conflict, RejectionConfirmed: true}
			}
		}
		return f.protocol.normal(call)
	})
	round := func() error {
		_, err := f.runner.Perform(background(), withRequest(fixtureWork("change", 60_000), "request-1"), nil)
		return err
	}
	for range 2 {
		if err := round(); err != nil {
			t.Fatalf("a round after a stopped one: %v", err)
		}
	}
	mu.Lock()
	loseNext = true
	mu.Unlock()
	if err := round(); err != nil {
		t.Fatal(err)
	}
	// The refused round ran nothing and stopped the session itself, so its retry starts.
	if err := round(); !IsInfrastructureFailure(err) {
		t.Fatalf("the round after a lost stop: %v, want an infrastructure failure", err)
	}
	if err := round(); err != nil {
		t.Fatalf("the retried round: %v", err)
	}
}

func TestAdmissionAuthorityAndPinnedVersionFailuresStayOrdinaryFailures(t *testing.T) {
	pinnedModel := newRunnerFixture(t)
	input := fixtureWork("change", 60_000)
	workRun(input).Set("model", "a-different-model")
	_, mismatch := pinnedModel.runner.Perform(background(), input, nil)
	wantCode(t, mismatch, domain.NotReady)
	if IsInfrastructureFailure(mismatch) {
		t.Fatal("a pinned-version mismatch is an infrastructure failure")
	}
	admission := newRunnerFixture(t)
	steps := newLifecycle(0, nil)
	steps.value.Started = func(context.Context, string) (float64, error) { return 0, domain.NewError(domain.NotReady) }
	_, refused := admission.runner.Perform(background(), fixtureWork("change", 60_000), steps.value)
	wantCode(t, refused, domain.NotReady)
	if IsInfrastructureFailure(refused) {
		t.Fatal("an admission refusal is an infrastructure failure")
	}
	denied := newRunnerFixture(t)
	denied.authority.set(func(context.Context, Scope) error { return domain.NewError(domain.Forbidden) })
	if _, forbidden := denied.runner.Perform(background(), fixtureWork("change", 60_000), nil); IsInfrastructureFailure(forbidden) {
		t.Fatal("an authority refusal is an infrastructure failure")
	}
	// An explicit refusal of the request itself is not retried either.
	invalid := newRunnerFixture(t)
	invalid.protocol.setHandler(func(call invocation) (Reply, error) {
		if call.control.Operation == rt.PurpleStart {
			return Reply{}, &TransportFailure{Code: domain.InvalidInput, RejectionConfirmed: true}
		}
		return invalid.protocol.normal(call)
	})
	_, rejected := invalid.runner.Perform(background(), fixtureWork("change", 60_000), nil)
	wantCode(t, rejected, domain.InvalidInput)
	if IsInfrastructureFailure(rejected) {
		t.Fatal("a refused request is an infrastructure failure")
	}
}

// Managed runtime readiness of the pinned adr-writer.

func TestAMissingOrOtherADRWriterReportsNoToolAndStartsNoWork(t *testing.T) {
	for name, version := range map[string]*string{"another version": ref("0.10.0"), "missing": nil} {
		t.Run(name, func(t *testing.T) {
			f := newRunnerFixture(t)
			probe := fixtureProbe()
			probe.Readiness.AdrWriter = version
			f.protocol.setHandler(func(call invocation) (Reply, error) {
				if call.control.Operation == rt.Probe {
					return Reply{Probe: probe}, nil
				}
				return f.protocol.normal(call)
			})
			// A management screen shows the ADR tool as needing preparation.
			if readiness, _ := f.runner.Readiness(background()); readiness.Runtime || readiness.AdrWriter != nil {
				t.Fatalf("readiness = %+v", readiness)
			}
			steps := newLifecycle(1000, nil)
			_, err := f.runner.Perform(background(), fixtureWork("baseline", 60_000), steps.value)
			wantCode(t, err, domain.ToolUnavailable)
			if len(steps.startedIDs()) != 0 || f.artifacts.prepared() != 0 || f.protocol.startCount() != 0 {
				t.Fatal("work was started")
			}
		})
	}
}
