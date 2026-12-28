package runshandler

import (
	"context"
	"math"
	"slices"
	"sync"

	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	requestshandler "github.com/haandol/milo/server/internal/api/features/requests/handler"
	ticketshandler "github.com/haandol/milo/server/internal/api/features/tickets/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/runrecords"
	"github.com/haandol/milo/server/internal/jsjson"
)

// ActiveStatuses are the statuses of work that has not ended: it may still be claimed, run or resumed.
var ActiveStatuses = []cstore.RunStatus{cstore.RunStatusQueued, cstore.RunStatusRunning, cstore.AwaitingUser,
	cstore.AwaitingExternal, cstore.RunStatusUnknown}

const (
	// MaxTimerMS is the longest wait a timer takes, in milliseconds.
	MaxTimerMS = 2_147_483_647
	// StepCheckMS is how often a step checks the admission and cancellation of the work it follows.
	StepCheckMS = 2_000
)

// The reasons a run's rounds and stops record, which the run's owner reads.
const (
	InterruptedRound = "중단된 실행의 부분 결과입니다. 완료와 코드 반영은 미확인입니다."
	UnacceptedRound  = "실행 중 허가·요청 상태·근거 또는 대상 코드 버전이 바뀌어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다."
	ScopeReview      = "승인된 계약 범위를 다시 확인해야 합니다."
	IsolationRound   = "실행 격리를 벗어난 쓰기가 감지되어 이 라운드의 결과를 수락하지 않았습니다. 변경과 검사는 근거로만 보존합니다."
	// ModelOutputRejectedReason is why a ticket's review ended without a verdict on a malformed model answer; a
	// later attempt reviews it.
	ModelOutputRejectedReason = "모델 결과가 티켓 리뷰 형식에 맞지 않아 받아들이지 않았습니다. 남은 한도 안에서 다시 리뷰합니다."
	// ReviewUnverifiedReason begins why a ticket's review ended without a verdict when only Milo's own causes
	// were left open; the causes follow, and a later attempt reviews it.
	ReviewUnverifiedReason = "Milo가 확인해야 할 원인만 남아 티켓 리뷰 판정을 기록하지 않았습니다. 남은 한도 안에서 다시 리뷰합니다. 원인:"
	// IsolationReason is why a run stopped after its runner saw a round cross an isolation boundary.
	IsolationReason = "실행 격리를 벗어난 쓰기가 감지되어 실행을 중단했습니다. 이 라운드의 결과는 근거로만 남았으며 수동 검토가 필요합니다."
	// EndedReason is why work waits for its owner once the end of an execution that could not be confirmed is
	// established.
	EndedReason = "확인하지 못했던 실행의 종료를 확인했습니다. 남은 한도로 재개할 수 있습니다."
	// HeldReason is why a run stopped while its request was held; the hold's release resumes it.
	HeldReason = "원본 티켓이 작업 상태 밖으로 옮겨져 작업을 보류했습니다. 티켓이 돌아오면 이어서 진행합니다."
)

// TemplateReason is why a round did not start Codex: its work template failed to parse or to render.
func TemplateReason(phase profiledomain.TemplatePhase) string {
	verb := "렌더링"
	if phase == profiledomain.TemplateParse {
		verb = "해석"
	}
	return "작업 지침 템플릿을 " + verb + "하지 못해 Codex를 시작하지 않았습니다 (template_" + string(phase) + "_error)."
}

// Attachable is the execution an earlier step started for the run and whose result nothing accepted yet, or ""
// when there is none: a round's result is accepted with its execution's identity, by an attempt or as an
// accepted plan or evaluation execution.
func Attachable(run *cstore.RunsClass) string {
	workID, ok := run.WorkID.Get()
	if !ok || workID == "" {
		return ""
	}
	for _, attempt := range run.Attempts {
		if attempt.WorkID != nil && *attempt.WorkID == workID {
			return ""
		}
	}
	if slices.Contains(run.PhaseWorkIDS, workID) {
		return ""
	}
	return workID
}

// CollectedRound is a round whose output a call collected without following its execution, with the run it
// belongs to (nil for work of no run).
type CollectedRound struct {
	RunID *string
	Round runtimeplatform.ModelCallRound
}

// Collecting is a runner reporter that keeps each collected round in into, in the order reported; it may be
// called from several goroutines.
func Collecting(into *[]CollectedRound) runtimeplatform.CollectedRounds {
	var mu sync.Mutex
	return func(round runtimeplatform.ModelCallRound, runID *string) {
		mu.Lock()
		defer mu.Unlock()
		*into = append(*into, CollectedRound{RunID: runID, Round: round})
	}
}

// awaitsExecution is the check, inside the transaction that records execution workID as sent, that run id still
// runs it: a run that ended, waits for its end to be confirmed, or names another execution sends nothing, so no
// execution starts for work whose stop or end is already recorded (runtimeplatform.Lifecycle.Sending).
func (r *Runs) awaitsExecution(id string) func(ctx context.Context, workID string) error {
	return func(ctx context.Context, workID string) error {
		current, err := r.getRun(ctx, id)
		if err != nil {
			return err
		}
		if current == nil || current.value.Status != cstore.RunStatusRunning {
			return fail(domain.Conflict)
		}
		if recorded, ok := current.value.WorkID.Get(); !ok || recorded != workID {
			return fail(domain.Conflict)
		}
		return nil
	}
}

// NewConductor is a new conductor's record, unconfirmed until its own execution is known to exist, as a run
// keeps it: id (a new UUID), since, confirmed, step.
func NewConductor(now float64) (*jsjson.Object, error) {
	id, err := platform.RandomUUID()
	if err != nil {
		return nil, err
	}
	return jsjson.Obj("id", id, "since", now, "confirmed", false, "step", nil), nil
}

// OccupiesSlot reports whether a run holds one of the installation's places for executing work and, for code
// changes, the single write reservation of its repository. Running work holds both. Work whose end could not
// be confirmed keeps holding them, because its process may still be executing or writing; only a confirmed
// end releases them. Work parked while the runner waits for a free worker keeps them too, so the place and
// the reservation are still its own once the runner lets it start; that waiting time is not counted as active
// time.
func OccupiesSlot(run *cstore.RunsClass) bool {
	return run.Status == cstore.RunStatusRunning || run.Stage == "termination_unknown" || run.Stage == "worker_waiting"
}

// ClaimPick is how a dispatcher's claim takes queued work that would take a free place now: the tickets
// feature's, whose tracker read sessions judge the picks.
type ClaimPick = ticketshandler.ClaimPick

// The claim's picks: claim the work now, let it keep that place while its ticket is read, or let it keep none.
const (
	Claim = ticketshandler.PickClaim
	Wait  = ticketshandler.PickWait
	Skip  = ticketshandler.PickSkip
)

// Requeued reports whether work left the execution that claimed it: someone cancelled it while it waited for
// a free worker and resumed it, so it is queued again for a fresh claim. The earlier execution must neither
// start it nor record an outcome over it.
func Requeued(run *cstore.RunsClass) bool {
	return run.Status == cstore.RunStatusQueued && run.Stage != "worker_waiting"
}

// ModifyingPullTask reports whether a pull request task is a modifying round of its request: a conflict
// resolution or a CI repair.
func ModifyingPullTask(kind cstore.RunKind) bool {
	return kind == cstore.PullLand || kind == cstore.PullRepair
}

// HeldStop reports whether stopped work ends held instead of cancelled: its request's hold was the only stop
// recorded on it, and neither its project nor its request (nil for none) ended meanwhile. The hold may have
// been released since.
func HeldStop(run *cstore.RunsClass, request *cstore.WorkRequest, projectActive bool) bool {
	return run.CancelRequested && run.StoppedByHold != nil && *run.StoppedByHold && projectActive &&
		(request == nil || request.State != cstore.WorkRequestStateCancelled)
}

// ReplayedRequest is the request a benchmark replay renders its work template over: its case's request
// revision as the case's run fixed it (the run's requestSnapshot), with the ticket and times its comparison
// read when it started, so every round of both arms renders the same request. It is the run's snapshot with
// the case request's members set over it, in the key order the TypeScript server gives it. Other work, and a
// run without a snapshot, has no case request (nil). A benchmark without the case is not_ready; a missing
// benchmark not_found.
func ReplayedRequest(ctx context.Context, c *platform.Context, run *jsjson.Object) (*jsjson.Object, error) {
	benchmark, ok := run.Object("benchmark")
	snapshot, fixed := run.Object("requestSnapshot")
	if !ok || !fixed {
		return nil, nil
	}
	id, _ := benchmark.String("id")
	raw, err := c.Store.Require(ctx, "benchmarks", id)
	if err != nil {
		return nil, err
	}
	stored, err := record(raw)
	if err != nil {
		return nil, err
	}
	caseKey, _ := benchmark.String("caseKey")
	requests, _ := stored.Object("caseRequests")
	read, ok := requests.Get(caseKey)
	if !ok || !jsjson.Truthy(read) {
		return nil, domain.NewError(domain.NotReady)
	}
	replayed := snapshot.Clone()
	if object, ok := read.(*jsjson.Object); ok {
		for _, key := range object.Keys() {
			value, _ := object.Get(key)
			replayed.Set(key, value)
		}
	}
	return replayed, nil
}

// InfrastructureRetry is a round that ended in an infrastructure failure before its work started. It carries
// the run's usage when the round began, so the failed attempt consumes neither a round nor active time.
type InfrastructureRetry struct {
	Code     string
	ActiveMS float64
	Rounds   float64
	// Window marks work that waits for the installation's daily token window to fall below its cap: no
	// failure, so it is counted as none and is due again after the profile's longest retry wait.
	Window bool
}

func (*InfrastructureRetry) Error() string { return "infrastructure_retry" }

// RunnerRun is the run as the runner receives it, from the run's record in stored key order: the rendered work
// instructions (harnessInstructions) in the profile in place of the template, without the evaluation probes, the
// fixed UI tests and the UI test report (an evaluation receives its UI tests apart, see evaluationInput; no build
// learns them or their results), the control service's retry and rate-limit records, which the runner never
// reads, and without any probe's
// text in a receipt's output (see domain.WithoutProbeText), its own and each attempt's business verification keeping
// no assessment probes. A change round's changes are its fixed start point (runrecords.ChangeStart), which the runner
// applies on the base commit; the runner never chooses where a round starts. Usage keeps only its input and
// output tokens (null without usage). Members it keeps stay where the record has them and new ones follow, as
// the TypeScript server spreads them; the context's runner then keeps only what the runtime contract defines.
func RunnerRun(run *jsjson.Object, harnessInstructions string) *jsjson.Object {
	visible := run.Clone()
	for _, key := range []string{"evaluationProbes", "evaluationUiTests", "uiTestReport", "retry", "rateLimits", "redraft"} {
		visible.Delete(key)
	}
	evaluationProbes := probesOf(member(run, "evaluationProbes"))
	// An evaluation's probes stay with the control service: no execution receives them through the run's
	// records, neither as they are nor through the output of a receipt that names their files or lines.
	blind := func(value any) any {
		verification, ok := value.(*jsjson.Object)
		if !ok || !jsjson.Truthy(value) {
			return value
		}
		assessment, assessed := verification.Object("assessment")
		var probes []cstore.EvaluationProbe
		if assessed {
			probes = probesOf(member(assessment, "probes"))
		}
		probes = append(probes, evaluationProbes...)
		outcome := func(value any) any {
			object := value.(*jsjson.Object)
			output, _ := object.String("output")
			return object.Clone().Set("output", domain.WithoutProbeText(output, probes))
		}
		receipt := func(value any) any {
			object := value.(*jsjson.Object)
			return object.Clone().Set("base", outcome(member(object, "base"))).Set("candidate", outcome(member(object, "candidate")))
		}
		blinded := verification.Clone()
		if assessed {
			receipts, _ := member(assessment, "receipts").([]any)
			blinded.Set("assessment", assessment.Clone().Set("probes", []any{}).Set("receipts", mapped(receipts, receipt)))
		}
		scenarios, _ := member(verification, "scenarios").([]any)
		return blinded.Set("scenarios", mapped(scenarios, func(value any) any {
			scenario := value.(*jsjson.Object)
			if probe := member(scenario, "probe"); jsjson.Truthy(probe) {
				return scenario.Clone().Set("probe", receipt(probe))
			}
			return scenario
		}))
	}
	if verification := member(visible, "businessVerification"); jsjson.Truthy(verification) {
		visible.Set("businessVerification", blind(verification))
	}
	attempts, _ := member(visible, "attempts").([]any)
	visible.Set("attempts", mapped(attempts, func(value any) any {
		attempt := value.(*jsjson.Object)
		if verification := member(attempt, "businessVerification"); jsjson.Truthy(verification) {
			return attempt.Clone().Set("businessVerification", blind(verification))
		}
		return attempt
	}))
	if kind, _ := run.String("kind"); kind == string(cstore.RunKindChange) {
		_, changes := runrecords.ChangeStart(run)
		visible.Set("changes", changes)
	}
	profile, _ := visible.Object("profile")
	visible.Set("profile", profile.Clone().Set("harnessInstructions", harnessInstructions))
	var usage any
	if object, ok := member(run, "usage").(*jsjson.Object); ok && jsjson.Truthy(object) {
		usage = jsjson.Obj("inputTokens", member(object, "inputTokens"), "outputTokens", member(object, "outputTokens"))
	}
	return visible.Set("usage", usage)
}

// member is an object's member, jsjson.Undefined when it has none.
func member(object *jsjson.Object, key string) any {
	if value, ok := object.Get(key); ok {
		return value
	}
	return jsjson.Undefined{}
}

func mapped(items []any, change func(any) any) []any {
	out := make([]any, len(items))
	for i, item := range items {
		out[i] = change(item)
	}
	return out
}

// probesOf reads evaluation probes from their JSON list: each one's command and files.
func probesOf(value any) []cstore.EvaluationProbe {
	items, _ := value.([]any)
	probes := make([]cstore.EvaluationProbe, 0, len(items))
	for _, item := range items {
		object, _ := item.(*jsjson.Object)
		var probe cstore.EvaluationProbe
		probe.ScenarioID, _ = object.String("scenarioId")
		commands, _ := member(object, "command").([]any)
		for _, part := range commands {
			text, _ := part.(string)
			probe.Command = append(probe.Command, text)
		}
		files, _ := member(object, "files").([]any)
		for _, file := range files {
			entry, _ := file.(*jsjson.Object)
			path, _ := entry.String("path")
			content, _ := entry.String("content")
			probe.Files = append(probe.Files, cstore.EvaluationProbeFile{Path: path, Content: content})
		}
		probes = append(probes, probe)
	}
	return probes
}

// KnownUsage reports whether the run's accumulated usage is on record: its active time, a whole number of
// rounds and, unless it waits for a runtime session, when its current active time began. Work without it is
// never charged as zero.
func KnownUsage(run *cstore.RunsClass) bool {
	finite := func(value float64) bool { return !math.IsNaN(value) && !math.IsInf(value, 0) }
	return finite(run.ActiveMS) && finite(run.Rounds) && run.Rounds == math.Trunc(run.Rounds) &&
		((run.ActiveSince != nil && finite(*run.ActiveSince)) || run.Stage == "worker_waiting")
}

// Stop is the cause a step's work is stopped with, naming when the termination grace began: the recorded
// cancellation or the allowance's end.
type Stop struct{ Since float64 }

func (*Stop) Error() string { return "stop" }

// StopSince is when the termination grace of a stopped run began: a cancelled run's from its recorded
// cancellation (never later than now), not from when a worker noticed it; otherwise now.
func StopSince(run *cstore.RunsClass, now float64) float64 {
	if at, ok := run.CancelRequestedAt.Get(); run.CancelRequested && ok {
		return math.Min(now, at)
	}
	return now
}

// RefuseByDecomposition fails with the decomposition rules' refusal of work of kind on the request, if any
// (see requestshandler.DecompositionRefusal).
func RefuseByDecomposition(ctx context.Context, c *platform.Context, request *cstore.WorkRequest, kind string, inProgress bool) error {
	code, err := requestshandler.DecompositionRefusal(ctx, c.Store, request, kind, inProgress)
	if err != nil {
		return err
	}
	if code != "" {
		return domain.NewError(code)
	}
	return nil
}

// ExecutionStep is how one execution of a run is driven. Resuming: the run's round already began in an
// earlier execution and is followed, not admitted or counted again. Attach: the execution an earlier step
// started, followed instead of starting new work. Detach: ends with a conductor's step, after which the work
// keeps running and the run is left as it is for the next step (nil never ends). Glance: with Detach, the step
// ends sooner, once the work it follows answered that it runs on (see runtimeplatform.Lifecycle.Glance).
type ExecutionStep struct {
	Resuming bool
	Attach   string
	Detach   context.Context
	Glance   bool
}

// PullTaskOutcome is what one pull request task answers: evidence recorded on the run, never a decision. The
// checks, pull request review, model, tool version and usage are always answered; changes, rounds,
// improvement and attempts only by a task that reports them (nil otherwise; reported changes or attempts are
// never nil).
type PullTaskOutcome struct {
	Checks      []cstore.CheckResult
	PullReview  *cstore.RunPullReview
	Model       *string
	ToolVersion *string
	Usage       *cstore.Usage
	Changes     []cstore.FileChange
	Rounds      *float64
	Improvement *cstore.RunImprovement
	Attempts    []cstore.RunAttempt
}

// PullTaskExecutor runs one admitted pull request task until ctx is cancelled; the answer is evidence recorded
// on the run, never a decision.
type PullTaskExecutor interface {
	Run(ctx context.Context, run *cstore.RunsClass, lifecycle *runtimeplatform.Lifecycle) (*PullTaskOutcome, error)
}
