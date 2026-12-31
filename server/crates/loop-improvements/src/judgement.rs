//! What the evaluation of an improvement request decides, and how the decided request is presented.

use base::Result;
use cstore::{Run, RunImprovement, RunStatus};
use ctx::Ctx;
use domain::{Code, REPEATED_FAILURE_ROUNDS};
use factory_loop_domain::improvement_of;
use jsjson::{Object, Value, obj};
use records::{Entry, put, required};
use rules::budget::run_budget;
use store::atomic;
use work_domain::runs::repeated_failure_reason;

use crate::Improvements;
use crate::improvements::is_decided;

const NOT_PASSED_REASON: &str = "평가가 통과하지 않았고 남은 한도가 없습니다.";
const EVALUATION_UNFINISHED: &str = "평가를 마치지 못했습니다.";
const UNCONFIRMED: &str = "약화 여부를 사람이 확인해야 하는 변경이 있습니다: ";

/// Whether building again may repair a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rebuild {
    Possible,
    /// The allowance is spent, or the comparison could not compare.
    Useless,
}

/// What follows an evaluation.
enum Decision {
    Passed,
    Rebuilt,
    /// The request ends without passing, for the reason.
    Stopped(String),
}

impl Improvements {
    /// Decides the request that waits for its comparison, as a product evaluation is judged by its receipts.
    ///
    /// Without a failure it passed. A failure is built again, with the failures as the feedback, while rounds and active time
    /// are left and the same failure did not end the last rounds; otherwise the request ends. Either end presents the build
    /// as one pull request, a draft unless it passed with nothing that only a person can judge. A publication that fails is
    /// continued by the next control pass.
    pub(crate) async fn judge(&self, ctx: &Ctx, run_id: &str, failures: &[String], rebuild: Rebuild) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let waiting = required::<Run>(ctx, store, run_id).await?.value;
        let spent_ms = self.comparison_spend(ctx, &waiting).await?;
        let decided = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, run_id).await?;
            let Some(batch) = improvement_of(&current.value).filter(|_| awaits_comparison(&current.value)) else {
                return Ok(None);
            };
            let decision = decide(&current, failures, rebuild, spent_ms);
            let record = decided_run(&current, batch, failures, decision).with("updatedAt", context.now());
            put::<Run>(&ctx, store, record, current.value.revision).await.map(Some)
        });
        let Some(decided) = decided.await? else { return Ok(()) };
        if decided.value.status == RunStatus::Queued || decided.value.changes.is_empty() {
            return Ok(());
        }
        let Some(administrator) = context.administrator(ctx, &decided.value.project_id).await? else {
            return Ok(());
        };
        let Run { id, project_id, .. } = &decided.value;
        // The next control pass continues a publication that fails.
        let _ = self.delivery.publish_improvement(ctx, &administrator.id, project_id, id).await;
        Ok(())
    }

    /// Presents a request whose build ended without the verdict of an evaluation, because its checks failed the same way
    /// three rounds in a row or its allowance ran out, as a draft of its last accepted change, with why.
    pub async fn presented(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let decided = atomic(store, ctx, |ctx| async move {
            let current = required::<Run>(&ctx, store, run_id).await?;
            let run = &current.value;
            let Some(batch) = improvement_of(run).filter(|_| is_decided(run) && !run.changes.is_empty()) else {
                return Ok(None);
            };
            if batch.commit.is_some() {
                return Ok(Some(current));
            }
            let reason = run.reason.as_deref().unwrap_or(EVALUATION_UNFINISHED);
            let mut record = current.object().clone();
            let commit = record.member("changes").clone();
            let improvement = record.object_mut("improvement").ok_or(Code::InternalError)?;
            improvement.set("commit", commit).set("draftReason", reason);
            let record = record.with("updatedAt", context.now());
            put::<Run>(&ctx, store, record, run.revision).await.map(Some)
        });
        let Some(decided) = decided.await? else { return Ok(()) };
        let Run { id, project_id, .. } = &decided.value;
        let Some(administrator) = context.administrator(ctx, project_id).await? else { return Ok(()) };
        self.delivery.publish_improvement(ctx, &administrator.id, project_id, id).await
    }
}

/// Whether the request waits for its comparison.
pub(crate) fn awaits_comparison(run: &Run) -> bool {
    run.status == RunStatus::AwaitingExternal && run.stage == "benchmark"
}

fn decide(current: &Entry<Run>, failures: &[String], rebuild: Rebuild, spent_ms: f64) -> Decision {
    let run = &current.value;
    let limits = run_budget(run).limits;
    // The allowance is the request's one: its builds and every comparison's replays together.
    let has_rounds = run.rounds < limits.rounds && run.active_ms + spent_ms < limits.active_ms;
    if failures.is_empty() {
        Decision::Passed
    } else if ended_last_rounds(current, failures) {
        Decision::Stopped(repeated_failure_reason())
    } else if rebuild == Rebuild::Useless {
        Decision::Stopped(failures.join(" "))
    } else if !has_rounds {
        Decision::Stopped(NOT_PASSED_REASON.to_owned())
    } else {
        Decision::Rebuilt
    }
}

/// Whether the evaluation is the [`REPEATED_FAILURE_ROUNDS`]th in a row with these failures.
fn ended_last_rounds(current: &Entry<Run>, failures: &[String]) -> bool {
    let failures = Value::from(failures);
    let earlier = evaluations(current).iter().rev().take(REPEATED_FAILURE_ROUNDS - 1);
    earlier.len() == REPEATED_FAILURE_ROUNDS - 1
        && earlier.into_iter().all(|evaluation| *evaluation.member("failures") == failures)
}

/// The evaluations of the request before this one, as stored.
fn evaluations(current: &Entry<Run>) -> &[Value] {
    current.object().member("improvement").member("evaluations").as_array().unwrap_or_default()
}

/// The record of the request once its evaluation is decided.
fn decided_run(current: &Entry<Run>, batch: &RunImprovement, failures: &[String], decision: Decision) -> Object {
    let run = &current.value;
    let mut evaluations = evaluations(current).to_vec();
    evaluations.push(obj! { "round" => run.rounds, "failures" => failures }.into());
    let mut record = current.object().clone();
    let commit = record.member("changes").clone();
    let is_rebuilt = matches!(decision, Decision::Rebuilt);
    if let Some(improvement) = record.object_mut("improvement") {
        improvement.set("evaluations", evaluations);
        if !is_rebuilt {
            improvement.set("commit", commit).set("draftReason", draft_reason(batch, failures));
        }
    }
    let verdict = match decision {
        Decision::Passed => Value::Null,
        Decision::Rebuilt | Decision::Stopped(_) => {
            let plan = run.plans.iter().flatten().last();
            obj! {
                "round" => run.rounds,
                "planRevision" => plan.map_or(1.0, |plan| plan.revision),
                "verdict" => obj! { "next" => "rebuild", "feedback" => failures.join(" ") },
                "followed" => if is_rebuilt { "rebuild" } else { "stop" },
            }
            .into()
        }
    };
    let record = record.with("evaluation", verdict).with("phase", "building");
    let (status, stage, reason) = match decision {
        Decision::Passed => ("completed", "checks_passed", None),
        Decision::Stopped(reason) => ("failed", "checks_failed", Some(reason)),
        Decision::Rebuilt => {
            return record
                .with("status", "queued")
                .with("stage", "queued")
                .with("reason", Value::Null)
                .with("conductor", Value::Null)
                .with("retry", Value::Null)
                .with("workId", Value::Null);
        }
    };
    record.with("status", status).with("stage", stage).with("reason", Value::or_null(reason))
}

/// Why the decided request's pull request stays a draft: what failed, or what only a person can judge; null for neither.
fn draft_reason(batch: &RunImprovement, failures: &[String]) -> Value {
    let unconfirmed = batch.unconfirmed.as_deref().unwrap_or_default();
    if !failures.is_empty() {
        failures.join(" ").into()
    } else if !unconfirmed.is_empty() {
        format!("{UNCONFIRMED}{}", unconfirmed.join(", ")).into()
    } else {
        Value::Null
    }
}
