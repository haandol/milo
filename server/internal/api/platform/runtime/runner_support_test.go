package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"regexp"
	"strings"
	"testing"
	"time"

	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func perform(kind rt.RuntimeReviewEvidenceSessionProfileStage, requestID *string, phase *rt.RuntimeWorkInputPhase) rt.RuntimeInput {
	work := &rt.RuntimeWorkInput{Phase: phase}
	work.Run.ID = "run"
	work.Run.ProjectID = "project"
	work.Run.Kind = kind
	work.Run.RequestID = requestID
	return rt.RuntimeInput{Kind: rt.Perform, Work: work}
}

func ref[T any](value T) *T { return &value }

var changeSessionName = regexp.MustCompile(`^milo-change-[0-9a-f]{48}$`)

func TestARequestsModifyingRoundsShareOneSessionAndEveryOtherTaskHasItsOwn(t *testing.T) {
	change := rt.RuntimeReviewEvidenceSessionProfileStageChange
	first := SessionFor(perform(change, ref("request-1"), nil), "work-1")
	second := SessionFor(perform(change, ref("request-1"), nil), "work-2")
	other := SessionFor(perform(change, ref("request-2"), nil), "work-3")
	baseline := SessionFor(perform(rt.RuntimeReviewEvidenceSessionProfileStageBaseline, nil, nil), "work-4")
	review := SessionFor(rt.RuntimeInput{Kind: rt.Assess}, "work-5")
	again := SessionFor(rt.RuntimeInput{Kind: rt.Assess}, "work-6")
	check := SessionFor(rt.RuntimeInput{Kind: rt.KindCheck}, "work-7")
	// The same request keeps its session, so the session storage carries its workspace between rounds.
	if second != first || !changeSessionName.MatchString(first) || len(first) < 33 {
		t.Fatalf("request sessions = %q, %q", first, second)
	}
	if other == first {
		t.Fatal("another request shares the session")
	}
	// Other work and reviews never see a request's cached workspace.
	seen := map[string]bool{}
	for _, session := range []string{first, other, baseline, review, again, check} {
		seen[session] = true
	}
	if len(seen) != 6 {
		t.Fatalf("sessions = %v", seen)
	}
	for _, session := range []string{baseline, review, again, check} {
		if !strings.HasPrefix(session, "milo-work-") {
			t.Fatalf("session = %q", session)
		}
	}
	// The session name derives from identifiers only.
	if strings.Contains(first, "request-1") {
		t.Fatalf("session = %q", first)
	}
	// A change run without a request shares its own run's session.
	if SessionFor(perform(change, nil, nil), "x") != ChangeSession("project", "run") {
		t.Fatal("a run without a request does not use its run's session")
	}
}

func TestBuildsUseTheRequestsSessionAndPlansAndEvaluationsTheirOwn(t *testing.T) {
	change := rt.RuntimeReviewEvidenceSessionProfileStageChange
	phase := func(value *rt.RuntimeWorkInputPhase, id string) string {
		return SessionFor(perform(change, ref("request-1"), value), id)
	}
	plan := phase(ref(rt.Plan), "w1")
	build := phase(ref(rt.RuntimeWorkInputPhaseBuild), "w2")
	evaluate := phase(ref(rt.Evaluate), "w3")
	evaluateAgain := phase(ref(rt.Evaluate), "w4")
	round := phase(nil, "w5")
	if !changeSessionName.MatchString(build) || round != build {
		t.Fatalf("build = %q, round = %q", build, round)
	}
	for _, session := range []string{plan, evaluate, evaluateAgain} {
		if !strings.HasPrefix(session, "milo-work-") {
			t.Fatalf("session = %q", session)
		}
	}
	if len(map[string]bool{plan: true, build: true, evaluate: true, evaluateAgain: true}) != 4 {
		t.Fatal("phases share a session")
	}
}

func TestChangeSessionsMatchTheTypeScriptClient(t *testing.T) {
	raw, err := os.ReadFile("testdata/typescript-runtime.json")
	if err != nil {
		t.Fatal(err)
	}
	var fixture struct {
		ChangeSessions []struct{ ProjectID, Owner, Session string }
	}
	if err := json.Unmarshal(raw, &fixture); err != nil {
		t.Fatal(err)
	}
	if len(fixture.ChangeSessions) == 0 {
		t.Fatal("empty fixture")
	}
	for _, c := range fixture.ChangeSessions {
		if got := ChangeSession(c.ProjectID, c.Owner); got != c.Session {
			t.Errorf("ChangeSession(%q, %q) = %s, want %s", c.ProjectID, c.Owner, got, c.Session)
		}
	}
}

func TestProcessOfNamesAChangeRunsModelProcess(t *testing.T) {
	change := rt.RuntimeReviewEvidenceSessionProfileStageChange
	for _, c := range []struct {
		input rt.RuntimeInput
		want  *cstore.RuntimeExecutionProcess
	}{
		{perform(change, nil, ref(rt.Plan)), ref(cstore.RuntimeExecutionProcessPlanning)},
		{perform(change, nil, ref(rt.Evaluate)), ref(cstore.RuntimeExecutionProcessEvaluating)},
		{perform(change, nil, ref(rt.RuntimeWorkInputPhaseBuild)), ref(cstore.RuntimeExecutionProcessModifying)},
		{perform(change, nil, nil), ref(cstore.RuntimeExecutionProcessModifying)},
		{perform(rt.RuntimeReviewEvidenceSessionProfileStageBaseline, nil, nil), nil},
		{rt.RuntimeInput{Kind: rt.Assess}, nil},
	} {
		got := ProcessOf(c.input)
		if (got == nil) != (c.want == nil) || (got != nil && *got != *c.want) {
			t.Errorf("ProcessOf = %v, want %v", got, c.want)
		}
	}
}

func TestRoundOfDescribesTheCollectedOutput(t *testing.T) {
	calls := []rt.ModelCall{{Model: "fixture-model", DurationMS: 2}}
	round := RoundOf("work-1", rt.RuntimeOutput{Result: &rt.RuntimeResult{Model: ref("fixture-model")}, ModelCalls: calls}, false)
	if round.WorkID != "work-1" || round.Model == nil || *round.Model != "fixture-model" || len(round.Calls) != 1 || round.Interrupted {
		t.Fatalf("round = %+v", round)
	}
	empty := RoundOf("work-2", rt.RuntimeOutput{}, true)
	if empty.Model != nil || empty.Calls == nil || len(empty.Calls) != 0 || !empty.Interrupted {
		t.Fatalf("round = %+v", empty)
	}
	if ready := Unavailable(); ready.Runtime || ready.Codex != nil || ready.AdrWriter != nil || ready.OntologyWriter != nil || ready.ModelConfigured {
		t.Fatalf("unavailable = %+v", ready)
	}
}

func TestDomainKeepsPublicFailuresAndHidesOthers(t *testing.T) {
	transport := &TransportFailure{Code: domain.NotReady, RejectionConfirmed: true}
	if Domain(transport) != error(transport) {
		t.Fatal("a transport failure was replaced")
	}
	if got := domain.Safe(Domain(errors.New("provider detail"))); got.Code != domain.ProviderUnavailable {
		t.Fatalf("Domain = %v", got)
	}
}

func TestClientFailureIsAnUnknownOutcomeKeepingThePrimaryCategory(t *testing.T) {
	err := error(&ClientFailure{PrimaryCode: domain.ProviderUnavailable})
	if domain.Safe(err).Code != domain.OutcomeUnknown || err.Error() != domain.OutcomeUnknown.Message() {
		t.Fatalf("err = %v", err)
	}
	var failure *ClientFailure
	if !errors.As(err, &failure) || failure.PrimaryCode != domain.ProviderUnavailable {
		t.Fatalf("primary = %+v", failure)
	}
	if domain.Safe(&ClientFailure{}).Code != domain.OutcomeUnknown {
		t.Fatal("a failure without a primary category is not an unknown outcome")
	}
}

func TestPauseWaitsOnePollOrEndsWithTheStepOrTheCall(t *testing.T) {
	stopped := func(err error) error { return errors.Join(errors.New("stopped"), err) }
	started := time.Now()
	if err := pauseFor(PollMS*time.Millisecond, context.Background(), nil, stopped); err != nil {
		t.Fatal(err)
	}
	if elapsed := time.Since(started); elapsed < PollMS*time.Millisecond {
		t.Fatalf("paused %v", elapsed)
	}
	detach, end := context.WithCancel(context.Background())
	go func() { time.Sleep(50 * time.Millisecond); end() }()
	if err := pauseFor(PollMS*time.Millisecond, context.Background(), detach, stopped); !errors.Is(err, ErrWorkDetached) {
		t.Fatalf("detached pause = %v", err)
	}
	// The call's own end wins over the step's: it is the caller's stop, not a detached step.
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := pauseFor(PollMS*time.Millisecond, ctx, detach, stopped); err == nil || errors.Is(err, ErrWorkDetached) || !errors.Is(err, context.Canceled) {
		t.Fatalf("stopped pause = %v", err)
	}
}
