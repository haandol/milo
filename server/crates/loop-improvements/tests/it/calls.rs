//! The recorded calls of the improvement batches and the pattern periods, made again.

use std::sync::Arc;

use base::Result;
use cstore::Benchmark;
use jsjson::Value;
use records::Entry;
use replaytest::{Answer, Case, World, replay};

use crate::recorded_calls::Taken;
use crate::recording::RECORDING;
use crate::review_rules::with_decision_basis;
use crate::runs::RecordedHooks;
use crate::services::Services;

/// The calls of the evolutions themselves are made again by the tests of `loop-evolutions`.
#[tokio::test(flavor = "multi_thread")]
async fn every_call_answers_and_writes_as_recorded() {
    let is_own = |case: &Case| case.service != "evolutions";
    let differences = replay(&RECORDING.calls, is_own, with_decision_basis, call).await;
    assert!(differences.is_empty(), "{} differences:\n{}", differences.len(), differences.join("\n"));
}

/// Makes one recorded call, with the other features answering, failing and writing as they did.
async fn call(case: &Case, world: &World) -> Result<Answer> {
    let Taken { hook_calls, uuids } = RECORDING.taken(case);
    let hooks = Arc::new(RecordedHooks::new(hook_calls, world.store.clone()));
    let services = Services::of(world, hooks.clone(), hooks.clone(), uuids);
    let answer = answer(&services, case, world).await;
    hooks.assert_all_made();
    answer.map(Answer::Given)
}

async fn answer(services: &Services, case: &Case, world: &World) -> Result<Value> {
    let Services { improvements, periods } = services;
    let (ctx, args) = (&world.ctx, &case.args);
    let (actor_id, project_id, run_id) = (&case.actor_id(), &args.text("projectId"), &args.text("runId"));
    let raw = args.member("raw");
    Ok(match case.call.as_str() {
        "actions" => improvements.actions(ctx, actor_id, project_id, run_id).await?.object().into(),
        "recompare" => improvements.recompare(ctx, actor_id, project_id, run_id, raw).await?.raw().into(),
        "end" => improvements.end(ctx, actor_id, project_id, run_id, raw).await?.raw().into(),
        "startPending" => {
            let started = improvements.start_pending(ctx, project_id).await?;
            Value::or_null(started.as_ref().map(Entry::raw))
        }
        "evaluate" => {
            improvements.evaluate(ctx, run_id).await?;
            Value::Null
        }
        "presented" => {
            improvements.presented(ctx, run_id).await?;
            Value::Null
        }
        "compared" => {
            let benchmark: Benchmark = jsjson::from_value(args.member("benchmark").clone())?;
            improvements.compared(ctx, &benchmark).await?;
            Value::Null
        }
        "due" => {
            periods.set_checked_at(args.number("checkedAt").map(|at| at as i64));
            periods.due(ctx).await?;
            Value::Null
        }
        "list" => periods.list(ctx, actor_id, project_id).await?.iter().map(Entry::raw).collect(),
        "start" => periods.start(ctx, actor_id, project_id, raw).await?.raw().into(),
        call => panic!("an unknown call {call}"),
    })
}
