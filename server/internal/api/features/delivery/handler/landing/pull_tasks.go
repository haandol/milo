package landing

import (
	"context"
	"strings"

	deliveryhandler "github.com/haandol/milo/server/internal/api/features/delivery/handler"
	"github.com/haandol/milo/server/internal/api/features/delivery/records"
	profiledomain "github.com/haandol/milo/server/internal/api/features/profile/domain"
	runshandler "github.com/haandol/milo/server/internal/api/features/runs/handler"
	"github.com/haandol/milo/server/internal/api/platform"
	runtimeplatform "github.com/haandol/milo/server/internal/api/platform/runtime"
	sourceport "github.com/haandol/milo/server/internal/connectors/source"
	rt "github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/budget"
	"github.com/haandol/milo/server/internal/jsjson"
)

// PullReviewInputs are what a pull request review reads from the review feature, which owns rubrics and the
// adopted model's review input.
type PullReviewInputs interface {
	// ActiveRubric is the rubric of the project's active review policy as a JSON value, nil when none is
	// active.
	ActiveRubric(ctx context.Context, projectID string) (any, error)
	// Ontology is the adopted model's input for reviewing the pull request as a JSON value, nil for none.
	Ontology(ctx context.Context, project *cstore.Project, remote *cstore.RemotePull) (any, error)
}

// PullTasks executes the pull request tasks the run scheduler admits: reviews, re-checks, required-CI repair
// rounds and conflict-resolution rounds. It is the runs feature's runshandler.PullTaskExecutor.
type PullTasks struct {
	ctx    *platform.Context
	inputs PullReviewInputs
	// resultObject is a runner's work result as the JSON object a round's attempt is written from; nil reads it
	// as the runtime contract's value, in that type's field order (tests keep the key order a recorded runner
	// answered in).
	resultObject func(result *runtimeplatform.WorkResult) *jsjson.Object
}

var _ runshandler.PullTaskExecutor = (*PullTasks)(nil)

// NewPullTasks is the executor of the context's pull request tasks, with the review feature's review inputs.
func NewPullTasks(c *platform.Context, inputs PullReviewInputs) *PullTasks {
	return &PullTasks{ctx: c, inputs: inputs}
}

// The texts a round's runner reads as its request.
const (
	repairTitle = "필수 CI 실패 수정"
	repairBody  = "Required CI failed on this pull request's current head and still failed after its re-run. The " +
		"workspace is that head. Fix the cause the repair evidence shows without widening the change and " +
		"without removing, skipping or weakening any CI step, check or test. The registered checks must pass."
	conflictTitle = "대상 브랜치 통합 충돌 해결"
	// endedWithoutResult is the summary a round's attempt keeps when the round ended without a change result.
	endedWithoutResult = "The round ended without a change result."
)

// conflictBody is what a conflict-resolution round's runner reads as its request.
var conflictBody = strings.Join([]string{
	"The target branch moved after this pull request was published. The workspace is the current target",
	`with the pull request's changes applied. Files containing "` + deliveryhandler.ConflictStart + `" show the pull request's`,
	`version first and the target's version after "` + deliveryhandler.ConflictMiddle + `", ending at "` + deliveryhandler.ConflictEnd + `".`,
	"Merge each such file so it keeps the intent of both versions, remove every marker, and change",
	"nothing else. The registered checks must pass on the result.",
}, " ")

// Run executes one admitted pull request task for the run scheduler: a re-check runs the registered checks on
// the task's head, a review assesses it, and a CI repair or conflict resolution works one counted modifying
// round. The head is read first and must be the task's exact head (conflict).
func (p *PullTasks) Run(ctx context.Context, run *cstore.RunsClass, lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	c := p.ctx
	task := run.PullTask
	if err := check(task != nil, domain.InvalidInput); err != nil {
		return nil, err
	}
	project, err := deliveryrecords.RequireValue[cstore.Project](ctx, c, "projects", run.ProjectID)
	if err != nil {
		return nil, err
	}
	credential, err := p.credential(ctx, project)
	if err != nil {
		return nil, err
	}
	snapshot, err := c.Source.Snapshot(ctx, project.Connection, credential, task.HeadSHA)
	if err != nil {
		return nil, err
	}
	if err := check(snapshot.SHA == task.HeadSHA, domain.Conflict); err != nil {
		return nil, err
	}
	scope := jsjson.Obj("projectId", project.ID, "actorId", run.ActorID, "runId", run.ID)
	remainingMS := budget.RunBudget(run).Limits.ActiveMS
	switch run.Kind {
	case cstore.PullCheck:
		return p.check(ctx, run, snapshot, scope, remainingMS, lifecycle)
	case cstore.PullLand:
		return p.resolveConflicts(ctx, run, project, credential, lifecycle)
	case cstore.PullRepair:
		return p.repairRequiredCI(ctx, run, project, snapshot, lifecycle)
	}
	return p.review(ctx, run, project, snapshot, scope, remainingMS, lifecycle)
}

func (p *PullTasks) credential(ctx context.Context, project *cstore.Project) (sourceport.Credential, error) {
	credential, err := p.ctx.Store.Secret(ctx, project.ID, project.Connection.CredentialID)
	if err != nil {
		return sourceport.Credential{}, err
	}
	return platform.SourceCredential(credential), nil
}

// check runs the registered checks on the task's head with the language tools the pinned profile declares, as
// a round's checks do. The tools' installation is repository output, kept as the task's one attempt only
// redacted and truncated.
func (p *PullTasks) check(ctx context.Context, run *cstore.RunsClass, snapshot *rt.RuntimeSnapshot, scope *jsjson.Object, remainingMS float64,
	lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	input := jsjson.Obj("snapshot", deliveryrecords.JSONValue(snapshot), "checks", deliveryrecords.JSONValue(run.Profile.Checks))
	if factory := run.Profile.Factory; factory != nil {
		if factory.Tools != nil {
			input.Set("tools", deliveryrecords.JSONValue(factory.Tools))
		}
		if factory.Hooks != nil && factory.Hooks.TimeoutMS != nil {
			input.Set("toolsTimeoutMs", *factory.Hooks.TimeoutMS)
		}
	}
	input.Set("remainingMs", remainingMS).Set("scope", scope)
	result, err := p.ctx.Runner.Check(ctx, input, lifecycle)
	if err != nil {
		return nil, err
	}
	var checks []cstore.CheckResult
	if err := deliveryrecords.DecodeJSON(deliveryrecords.JSONValue(result.Checks), &checks); err != nil {
		return nil, err
	}
	if checks == nil {
		checks = []cstore.CheckResult{}
	}
	outcome := &runshandler.PullTaskOutcome{Checks: checks}
	hooks, err := runshandler.RoundHooks(ctx, p.ctx.Store, run.ProjectID, result.Hooks)
	if err != nil {
		return nil, err
	}
	if len(hooks) > 0 {
		summary := "Installed the declared language tools and ran the registered checks."
		for _, hook := range hooks {
			if hook.Status != cstore.HookResultStatusPassed {
				summary = "The declared language tools could not be installed; no registered check ran."
				break
			}
		}
		outcome.Attempts = []cstore.RunAttempt{{Round: run.Rounds, Checks: checks, Summary: summary, Hooks: hooks}}
	}
	return outcome, nil
}

// review assesses the task's head with the active rubric, the adopted model's input, the request and the
// scenarios the delivered run's evaluation accepted without execution evidence, which are the review's to
// judge from the code.
func (p *PullTasks) review(ctx context.Context, run *cstore.RunsClass, project *cstore.Project, snapshot *rt.RuntimeSnapshot, scope *jsjson.Object,
	remainingMS float64, lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	c := p.ctx
	pull, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", run.PullTask.PullID)
	if err != nil {
		return nil, err
	}
	delivered, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", pull.RunID)
	if err != nil {
		return nil, err
	}
	rubric, err := p.inputs.ActiveRubric(ctx, project.ID)
	if err != nil {
		return nil, err
	}
	ontology, err := p.inputs.Ontology(ctx, project, &pull.Remote)
	if err != nil {
		return nil, err
	}
	var request any
	if frozen, ok := run.RequestSnapshot.Get(); ok {
		request = jsjson.Obj("title", frozen.Title, "body", frozen.Body)
	}
	scenarios, _ := deliveryrecords.Member(delivered.Object, "analysisSnapshot", "workScope", "scenarios").([]any)
	verified, _ := deliveryrecords.Member(delivered.Object, "businessVerification", "scenarios").([]any)
	behaviors := make([]any, len(scenarios))
	for i, scenario := range scenarios {
		behavior := jsjson.Obj("scenarioId", deliveryrecords.Member(scenario, "id"), "criterion", deliveryrecords.Member(scenario, "criterion"),
			"expectedOutcome", deliveryrecords.Member(scenario, "expectedOutcome"))
		for _, item := range verified {
			if deliveryrecords.Member(item, "id") == deliveryrecords.Member(scenario, "id") {
				if deliveryrecords.Member(item, "evidence") == "unexecuted" {
					behavior.Set("unexecuted", true)
				}
				break
			}
		}
		behaviors[i] = behavior
	}
	input := jsjson.Obj("snapshot", deliveryrecords.JSONValue(snapshot), "pull", deliveryrecords.JSONValue(deliveryhandler.ReviewedPull(&pull.Remote)), "rubric", rubric,
		"ontology", ontology, "request", request, "behaviors", behaviors, "remainingMs", remainingMS, "scope", scope)
	result, err := c.Runner.Assess(ctx, input, lifecycle)
	if err != nil {
		return nil, err
	}
	var review cstore.PullReview
	if err := deliveryrecords.DecodeJSON(deliveryrecords.JSONValue(result.Review), &review); err != nil {
		return nil, err
	}
	model, toolVersion := result.Model, result.ToolVersion
	outcome := &runshandler.PullTaskOutcome{Checks: []cstore.CheckResult{}, Model: &model, ToolVersion: &toolVersion,
		PullReview: &cstore.RunPullReview{Review: review,
			Revision: cstore.ReviewRevision{ProfileID: run.Profile.ID, ProfileRevision: run.Profile.Revision, Model: model}}}
	if result.Usage != nil {
		var usage cstore.Usage
		if err := deliveryrecords.DecodeJSON(deliveryrecords.JSONValue(result.Usage), &usage); err != nil {
			return nil, err
		}
		outcome.Usage = cachedWithinInput(&usage)
	}
	return outcome, nil
}

// round is one modifying round of a pull request task: the commit it works from with changes applied on
// snapshot, what its runner reads as the request, and its repair evidence (nil for none).
type round struct {
	sourceSHA      string
	changes        []cstore.FileChange
	snapshot       *rt.RuntimeSnapshot
	title, body    string
	repairEvidence *jsjson.Object
}

// repairRequiredCI is a counted repair round on the verified head whose required CI still fails. The
// workspace is that head; the repair evidence is the control service's record of the failing CI, provider
// text marked as data.
func (p *PullTasks) repairRequiredCI(ctx context.Context, run *cstore.RunsClass, project *cstore.Project, head *rt.RuntimeSnapshot,
	lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	task := run.PullTask
	if err := check(head.Complete && head.SHA == task.HeadSHA, domain.NotReady); err != nil {
		return nil, err
	}
	return p.pullRound(ctx, run, project, round{sourceSHA: task.HeadSHA, changes: []cstore.FileChange{}, snapshot: head,
		title: repairTitle, body: repairBody, repairEvidence: domain.CIRepairEvidence(task.Failures)}, lifecycle)
}

// resolveConflicts is a conflict-resolution round of a pull request: the code-modification runner works on the
// target tip with the pull request's clean changes applied and each overlapping file marked with both
// versions, then runs the registered checks. The round counts against the request's allowance like any other
// round.
func (p *PullTasks) resolveConflicts(ctx context.Context, run *cstore.RunsClass, project *cstore.Project, credential sourceport.Credential,
	lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	c := p.ctx
	task := run.PullTask
	pull, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", task.PullID)
	if err != nil {
		return nil, err
	}
	delivered, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", pull.RunID)
	if err != nil {
		return nil, err
	}
	base := delivered.SourceSHA
	if integrated, ok := pull.IntegratedBase.Get(); ok {
		base = integrated
	}
	snapshots := make([]*rt.RuntimeSnapshot, 3)
	var first error
	// Every read is made, and the first failure fails them, as Promise.all does.
	for i, sha := range []string{base, task.HeadSHA, task.BaseSHA} {
		snapshot, err := c.Source.Snapshot(ctx, project.Connection, credential, sha)
		if err != nil && first == nil {
			first = err
		}
		snapshots[i] = snapshot
	}
	if first != nil {
		return nil, first
	}
	prepared := deliveryhandler.ConflictWorkspace(snapshots[1], snapshots[2], snapshots[0])
	if err := check(prepared != nil, domain.NotReady); err != nil {
		return nil, err
	}
	return p.pullRound(ctx, run, project, round{sourceSHA: task.BaseSHA, changes: prepared, snapshot: snapshots[2],
		title: conflictTitle, body: conflictBody}, lifecycle)
}

// templateRequest is what a work template reads of a request as stored.
func templateRequest(request *cstore.WorkRequest) *profiledomain.TemplateRequest {
	if request == nil {
		return nil
	}
	out := &profiledomain.TemplateRequest{ID: request.ID, Title: request.Title, Body: request.Body, Source: request.Source,
		CreatedAt: request.CreatedAt, UpdatedAt: request.UpdatedAt}
	if ticket, ok := request.Ticket.Get(); ok {
		out.Ticket = &ticket
	}
	return out
}

// pullRound is one counted modifying round of a pull request task. Its work instructions are rendered first,
// as a change round's are, over the request and its ticket with the request's earlier rounds as the attempt
// (see profiledomain.WorkInstructions): a template error ends the task before the round counts or Codex
// starts. The round counts as one of the request's rounds when it begins, whatever it ends with, and none
// begins once the request's rounds are used up (budget_exhausted); a later step that follows the round's
// execution counts nothing again. The task's own fields stay out of the runner's input; the request's earlier
// rounds are in it, so the runner knows that a missing cached workspace of the request was removed rather than
// never made. Whatever the round ended with, it is recorded on the task as one attempt (see recordPullRound).
// Only a complete result within the round's isolation becomes the task's result; any other round fails the
// task (tool_unavailable), and the run scheduler stops one the runner saw cross its isolation for manual
// review.
func (p *PullTasks) pullRound(ctx context.Context, run *cstore.RunsClass, project *cstore.Project, work round,
	lifecycle *runtimeplatform.Lifecycle) (*runshandler.PullTaskOutcome, error) {
	c := p.ctx
	pull, err := deliveryrecords.RequireValue[cstore.PullsClass](ctx, c, "pulls", run.PullTask.PullID)
	if err != nil {
		return nil, err
	}
	delivered, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", pull.RunID)
	if err != nil {
		return nil, err
	}
	var request *cstore.WorkRequest
	if run.RequestID != nil && *run.RequestID != "" {
		if request, err = deliveryrecords.RequireValue[cstore.WorkRequest](ctx, c, "requests", *run.RequestID); err != nil {
			return nil, err
		}
	}
	counted, err := deliveryrecords.RequireValue[cstore.RunsClass](ctx, c, "runs", run.ID)
	if err != nil {
		return nil, err
	}
	runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &run.ProjectID)
	if err != nil {
		return nil, err
	}
	// The request's rounds before this one; a later step following the round finds it counted already.
	_, used, err := budget.Usage(runs, counted, float64(c.Now()))
	if err != nil {
		return nil, err
	}
	harness, err := profiledomain.WorkInstructions(*run, templateRequest(request), int(used-counted.Rounds))
	if err != nil {
		return nil, err
	}
	err = c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.ID)
		if err != nil || current.Value.Rounds > 0 {
			return err
		}
		runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &run.ProjectID)
		if err != nil {
			return err
		}
		_, rounds, err := budget.Usage(runs, current.Value, float64(c.Now()))
		if err != nil {
			return err
		}
		if err := check(rounds < budget.RunBudget(current.Value).Limits.Rounds, domain.BudgetExhausted); err != nil {
			return err
		}
		_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs", current.Object.Clone().Set("rounds", 1.0).Set("updatedAt", c.Now()),
			current.Value.Revision)
		return err
	})
	if err != nil {
		return nil, err
	}
	// The context's runner keeps only what the runtime contract defines, never the task's control records.
	visible := deliveryrecords.JSONValue(run).(*jsjson.Object)
	visible.Delete("pullTask")
	visible.Delete("evaluationProbes")
	visible.Delete("evaluationUiTests")
	visible.Delete("uiTestReport")
	profile := deliveryrecords.Member(visible, "profile").(*jsjson.Object).Clone().Set("harnessInstructions", harness)
	// Only that the request's earlier rounds ran matters to the runner, as for a change run's rounds.
	earlier, _ := deliveryrecords.Member(delivered.Object, "attempts").([]any)
	attempts := make([]any, len(earlier))
	for i, attempt := range earlier {
		attempts[i] = jsjson.Obj("round", deliveryrecords.Member(attempt, "round"), "checks", deliveryrecords.Member(attempt, "checks"), "summary", deliveryrecords.Member(attempt, "summary"))
	}
	runner := visible.Set("kind", string(cstore.RunKindChange)).Set("profile", profile).Set("sourceSha", work.sourceSHA).
		Set("changes", deliveryrecords.JSONValue(work.changes)).Set("checks", []any{}).Set("attempts", attempts).Set("analysisSnapshot", nil)
	// The project without its connection, which the runner never receives.
	visibleProject := deliveryrecords.JSONValue(project).(*jsjson.Object)
	visibleProject.Delete("connection")
	var evidence any
	if work.repairEvidence != nil {
		evidence = work.repairEvidence
	}
	input := jsjson.Obj("run", runner, "remainingMs", budget.RunBudget(run).Limits.ActiveMS, "project", visibleProject,
		"snapshot", deliveryrecords.JSONValue(work.snapshot), "request", jsjson.Obj("title", work.title, "body", work.body), "analysis", nil,
		"decisions", []any{}, "ontology", nil, "previousFailure", nil, "repairEvidence", evidence)
	result, err := c.Runner.Perform(ctx, input, lifecycle)
	if err != nil {
		return nil, err
	}
	answer := p.result(result)
	if err := p.recordPullRound(ctx, run, result, answer); err != nil {
		return nil, err
	}
	candidate := deliveryrecords.Member(answer, "candidate")
	// The runs scheduler stops a task whose recorded round crossed its isolation for manual review.
	if err := check(deliveryrecords.Member(candidate, "kind") == "change" && !jsjson.Truthy(deliveryrecords.Member(answer, "interrupted")) &&
		!jsjson.Truthy(deliveryrecords.Member(answer, "isolationViolated")), domain.ToolUnavailable); err != nil {
		return nil, err
	}
	outcome := &runshandler.PullTaskOutcome{Model: &result.Model, ToolVersion: &result.ToolVersion}
	if err := deliveryrecords.DecodeJSON(orEmpty(deliveryrecords.Member(candidate, "checks")), &outcome.Checks); err != nil {
		return nil, err
	}
	if err := deliveryrecords.DecodeJSON(orEmpty(deliveryrecords.Member(candidate, "changes")), &outcome.Changes); err != nil {
		return nil, err
	}
	if outcome.Checks == nil {
		outcome.Checks = []cstore.CheckResult{}
	}
	if outcome.Changes == nil {
		outcome.Changes = []cstore.FileChange{}
	}
	if result.Usage != nil {
		var usage cstore.Usage
		if err := deliveryrecords.DecodeJSON(deliveryrecords.JSONValue(result.Usage), &usage); err != nil {
			return nil, err
		}
		outcome.Usage = cachedWithinInput(&usage)
	}
	return outcome, nil
}

func orEmpty(value any) any {
	if deliveryrecords.Nullish(value) {
		return []any{}
	}
	return value
}

// result is a runner's work result as the JSON object a round's attempt is written from.
func (p *PullTasks) result(result *runtimeplatform.WorkResult) *jsjson.Object {
	if p.resultObject != nil {
		return p.resultObject(result)
	}
	object, _ := deliveryrecords.JSONValue(result.RuntimeWorkResult).(*jsjson.Object)
	if object == nil {
		object = jsjson.NewObject()
	}
	return object
}

// recordPullRound keeps a pull request round's record on its task as the task's one attempt, numbered among the
// request's rounds: the trusted runner's report of the cache use and of the workspace hooks, redacted against
// the project's secrets and truncated, the actual checks, the summary and the round's actual changes. It is
// written before the round's outcome is judged, so a round that ended without a result, crossed its isolation
// or was not accepted keeps it too; its changes stay evidence there, since only a completed task's own changes
// are ever published or integrated. It names no execution: the task accepts the result only when it
// completes, and until then a later step may still follow the execution for it.
func (p *PullTasks) recordPullRound(ctx context.Context, run *cstore.RunsClass, result *runtimeplatform.WorkResult, answer *jsjson.Object) error {
	c := p.ctx
	candidate := deliveryrecords.Member(answer, "candidate")
	change := deliveryrecords.Member(candidate, "kind") == "change"
	hooks, err := runshandler.RoundHooks(ctx, c.Store, run.ProjectID, result.Hooks)
	if err != nil {
		return err
	}
	return c.Store.Atomic(ctx, func(ctx context.Context) error {
		current, err := deliveryrecords.Require[cstore.RunsClass](ctx, c, "runs", run.ID)
		if err != nil {
			return err
		}
		runs, err := deliveryrecords.ListValues[cstore.RunsClass](ctx, c, "runs", &run.ProjectID)
		if err != nil {
			return err
		}
		_, rounds, err := budget.Usage(runs, current.Value, float64(c.Now()))
		if err != nil {
			return err
		}
		var checks, summary any = []any{}, endedWithoutResult
		if change {
			checks = orEmpty(deliveryrecords.Member(candidate, "checks"))
			if text := deliveryrecords.Member(candidate, "summary"); !deliveryrecords.Nullish(text) {
				summary = text
			}
		}
		// The request's rounds other than this task's, and this one.
		attempt := jsjson.Obj("round", rounds-current.Value.Rounds+1, "checks", checks, "summary", summary)
		if change {
			attempt.Set("changes", deliveryrecords.Member(candidate, "changes"))
		}
		if jsjson.Truthy(deliveryrecords.Member(answer, "stalled")) {
			process := deliveryrecords.Member(answer, "stalledProcess")
			if deliveryrecords.Nullish(process) {
				process = string(rt.RuntimeWorkResultStalledProcessModifying)
			}
			attempt.Set("stalled", true).Set("stalledProcess", process)
		}
		if jsjson.Truthy(deliveryrecords.Member(answer, "isolationViolated")) {
			attempt.Set("isolationViolated", true)
		}
		if workspace := deliveryrecords.Member(answer, "workspace"); jsjson.Truthy(workspace) {
			attempt.Set("workspace", workspace)
		}
		if len(hooks) > 0 {
			attempt.Set("hooks", runshandler.HookRecords(hooks))
		}
		_, err = deliveryrecords.Put[cstore.RunsClass](ctx, c, "runs", current.Object.Clone().Set("attempts", []any{attempt}).Set("updatedAt", c.Now()),
			current.Value.Revision)
		return err
	})
}

// cachedWithinInput is a task's reported usage with its cached input kept only as a part of its input: a report of
// more cached input than input is not counted as cached.
func cachedWithinInput(usage *cstore.Usage) *cstore.Usage {
	if usage.CachedInputTokens != nil && *usage.CachedInputTokens > usage.InputTokens {
		usage.CachedInputTokens = nil
	}
	return usage
}
