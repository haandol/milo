use std::collections::HashSet;

use base::Result;
use cstore::{Run, RunKind, RunPhase, RunStatus};
use ctx::Ctx;
use domain::{Code, REPLAN_LIMIT, ensure};
use jsjson::{JsStr, Object, Value, obj};
use platform::Context;
use records::{Entry, put, required};
use rules::budget::{ended_active_time, ended_despite_hold, run_budget};
use store::atomic;

use crate::phases::{fixed_analysis, replans_used, request_of, stalled_reason, with_consumed};
use crate::results::{CandidateResults, return_to_decision};
use crate::usage::{rate_limits_after, round_usage, used_allowance};
use crate::values::{is_text, items, text};

const PROBLEMS_UNATTENDED_REASON: &str = "계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 벤치마크 재실행은 사람을 기다리지 않으므로 이 재실행을 실패로 끝냈습니다.";
const PROBLEMS_REASON: &str =
    "계획이 승인된 업무 시나리오를 그대로 실행할 수 없다고 보고했습니다. 시나리오를 다시 확인해야 합니다.";
const MALFORMED_REASON: &str = "계획 출력이 계획 형식에 맞지 않았습니다.";
const INCOMPLETE_REASON: &str =
    "계획이 필수 업무 시나리오마다 인터페이스와 테스트 방법을 하나씩 정하지 않았습니다.";

impl CandidateResults {
    /// Adopts a plan phase's plan without a person, when it plans every required scenario of the fixed scope exactly once,
    /// each with an interface and a test method that are not blank; the approved wording stays the scenario's own. The run
    /// must be a change run and the result a change result (`invalid_input`) with a fixed scope (`not_ready`).
    ///
    /// - A plan that reports an approved scenario as not executable as approved, or as having to change, is kept as evidence
    ///   and returns the request to its decision. A benchmark replay or an improvement request waits for no person, so such
    ///   a plan ends it failed.
    /// - A plan that does not cover the scope, or a stalled planner, is planned again while re-plans are left
    ///   ([`REPLAN_LIMIT`] across the request's runs) and a round and active time remain; otherwise the run fails.
    /// - A new plan revision fixes no probes: its first evaluation writes them, except for a benchmark replay, whose case
    ///   fixed them.
    pub async fn accept_plan(&self, ctx: &Ctx, id: &str, result: &Object) -> Result<()> {
        let context = &*self.context;
        atomic(&*context.store, ctx, |ctx| async move { accept_plan(&ctx, context, id, result).await }).await
    }
}

async fn accept_plan(ctx: &Ctx, context: &Context, id: &str, result: &Object) -> Result<()> {
    let store = &*context.store;
    let run = required::<Run>(ctx, store, id).await?;
    let is_change = run.value.kind == RunKind::Change
        && is_text(result.member("candidate").member("kind"), RunKind::Change.as_str());
    ensure(is_change, Code::InvalidInput)?;
    let actor = context.user(ctx, &run.value.actor_id).await?;
    let request = request_of(ctx, context, &run.value).await?;
    let scope = fixed_analysis(&run, request.as_ref()).member("workScope");
    ensure(scope.truthy(), Code::NotReady)?;

    let attempts = run.value.plan_attempts.unwrap_or_default() + 1.0;
    let recorded = run
        .object()
        .clone()
        .with("model", result.member("model"))
        .with("toolVersion", result.member("toolVersion"))
        .with("usage", round_usage(&run, result))
        .with("rateLimits", rate_limits_after(&run, result.member("rateLimits")))
        .with("planAttempts", attempts);
    let recorded = with_consumed(recorded, &run.value, result).with("updatedAt", context.now());
    // A planner that stalled returned no plan, whatever the result carries.
    let plan = if result.truthy("stalled") { &Value::Undefined } else { result.member("plan") };
    let scenario_ids: Vec<&JsStr> =
        items(scope.member("scenarios")).iter().filter_map(|scenario| scenario.member("id").as_js()).collect();

    let action = if plan.truthy() && !items(plan.member("scenarioProblems")).is_empty() {
        let is_unattended = run.value.benchmark.is_some() || run.value.improvement.is_some();
        let ended = with_problems(ctx, context, &run.value, recorded, plan, is_unattended).await?;
        put::<Run>(ctx, store, ended, run.value.revision).await?;
        if let Some(request) = request.filter(|_| !is_unattended) {
            return_to_decision(ctx, context, &request).await?;
        }
        "run.plan_review"
    } else if plans_every_scenario_once(plan, &scenario_ids) {
        let adopted = with_plan(context, &run, recorded, plan, &scenario_ids);
        put::<Run>(ctx, store, adopted, run.value.revision).await?;
        "run.plan_adopted"
    } else {
        let rejected = with_rejection(ctx, context, &run.value, recorded, result, attempts).await?;
        return put::<Run>(ctx, store, rejected, run.value.revision).await.map(drop);
    };
    store.audit(ctx, &run.value.project_id, &actor.id, action, id, context.now())
}

/// The run ended by a plan that reports approved scenarios it cannot execute.
async fn with_problems(
    ctx: &Ctx,
    context: &Context,
    run: &Run,
    recorded: Object,
    plan: &Value,
    is_unattended: bool,
) -> Result<Object> {
    // The ticket shows its requester these reasons, so a secret in one never reaches the record.
    let redactor = context.store.redactor(ctx, &run.project_id).await?;
    let problems: Value = items(plan.member("scenarioProblems"))
        .iter()
        .map(|problem| {
            let reason = redactor.redact(&text(problem.member("reason")));
            problem.as_object().cloned().unwrap_or_default().with("reason", reason)
        })
        .collect();
    let now = context.now();
    let (status, stage, reason) = if is_unattended {
        (RunStatus::Failed, "plan_invalid", PROBLEMS_UNATTENDED_REASON)
    } else {
        // Once the scenarios are confirmed again, the run plans anew.
        (RunStatus::AwaitingUser, "scope_review", PROBLEMS_REASON)
    };
    Ok(ended_despite_hold(ended_active_time(recorded, run, now as f64), run)
        .with("planReview", obj! { "problems" => problems, "at" => now })
        .with("phase", RunPhase::Planning.as_str())
        .with("status", status.as_str())
        .with("stage", stage)
        .with("reason", reason))
}

/// Whether the plan has every required scenario once, each with an interface and a test method that say something.
fn plans_every_scenario_once(plan: &Value, scenario_ids: &[&JsStr]) -> bool {
    let planned = items(plan.member("scenarios"));
    let distinct: HashSet<&JsStr> = planned.iter().filter_map(|item| item.member("scenarioId").as_js()).collect();
    let says = |item: &Value, member: &str| item.member(member).as_js().is_some_and(|text| !text.trim().is_empty());
    plan.truthy()
        && planned.len() == scenario_ids.len()
        && distinct.len() == scenario_ids.len()
        && distinct.iter().all(|id| scenario_ids.contains(id))
        && planned.iter().all(|item| says(item, "interface") && says(item, "testMethod"))
}

/// The run with the plan adopted as its next revision.
fn with_plan(
    context: &Context,
    run: &Entry<Run>,
    mut recorded: Object,
    plan: &Value,
    scenario_ids: &[&JsStr],
) -> Object {
    let mut plans = items(run.object().member("plans")).to_vec();
    // In the fixed scope's order, so every revision lists the scenarios alike.
    let planned = items(plan.member("scenarios"));
    let of_scenario = |id: &&JsStr| {
        planned.iter().find(|item| item.member("scenarioId").as_js().is_some_and(|other| other == *id))
    };
    let mut adopted = obj! {
        "revision" => plans.len() + 1,
        "scenarios" => scenario_ids.iter().filter_map(of_scenario).collect::<Value>(),
        "notes" => plan.member("notes"),
    };
    let evaluation = run.object().member("evaluation");
    if !plans.is_empty() && is_text(evaluation.member("followed"), "replan") {
        let feedback = evaluation.member("verdict").member("feedback");
        adopted.set("replanOf", obj! { "round" => evaluation.member("round"), "feedback" => feedback });
    }
    adopted.set("createdAt", context.now());
    plans.push(adopted.into());
    recorded.set("plans", plans);
    if run.value.benchmark.is_none() {
        recorded.set("evaluationProbes", Value::Array(vec![]));
        // A new plan revision's first evaluation fixes its own UI tests.
        recorded.delete("evaluationUiTests");
    }
    recorded
        .with("planRejection", Value::Null)
        .with("phase", RunPhase::Building.as_str())
        .with("stage", "building")
        .with("reason", Value::Null)
}

/// The run whose plan phase gave no plan that covers its scope. Planning again is a re-plan of the request, which is
/// allowed only while a round is left to build the plan in.
async fn with_rejection(
    ctx: &Ctx,
    context: &Context,
    run: &Run,
    recorded: Object,
    result: &Object,
    attempts: f64,
) -> Result<Object> {
    let used = used_allowance(ctx, context, run).await?;
    let limits = run_budget(run).limits;
    let is_replanned = replans_used(ctx, context, run, attempts).await? < REPLAN_LIMIT as f64
        && used.rounds < limits.rounds
        && used.active_ms < limits.active_ms;
    let reason = if result.truthy("stalled") {
        stalled_reason(run, &text(result.member("stalledProcess")))
    } else if !result.truthy("plan") {
        MALFORMED_REASON.to_owned()
    } else {
        INCOMPLETE_REASON.to_owned()
    };
    let rejected = if is_replanned {
        recorded
            .with("phase", RunPhase::Planning.as_str())
            .with("status", RunStatus::Running.as_str())
            .with("stage", "replanning")
            .with("reason", Value::Null)
    } else {
        ended_despite_hold(ended_active_time(recorded, run, context.now() as f64), run)
            .with("phase", RunPhase::Planning.as_str())
            .with("status", RunStatus::Failed.as_str())
            .with("stage", "plan_invalid")
            .with("reason", &reason)
    };
    // What the next plan phase is told is the control service's own finding, kept apart from the evaluator's feedback,
    // which stays for the plan that follows it.
    Ok(rejected.with("planRejection", reason))
}
