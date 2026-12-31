//! What the runner refuses before a round starts, and what it tells its caller as one runs.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use cruntime::{RuntimeError, RuntimeObservationPhase as Phase, RuntimeWorkInput};
use ctx::Ctx;
use domain::Stage;
use rt_process::RuntimeFailure;
use rt_runner::{Hooks, RoundResult};
use serde_json::json;

use crate::harness::json::assert_matches;
use crate::harness::work::{answer_check, change, digest, work};
use crate::harness::{Setup, action, perform};

#[tokio::test]
async fn work_fixed_for_another_model_tool_or_source_is_refused_before_it_starts() {
    let changes: [fn(&mut RuntimeWorkInput); 4] = [
        |work| work.run.model = Some("another-model".to_owned()),
        |work| work.run.tool_version = Some("another-version".to_owned()),
        |work| work.snapshot.sha = digest("another source")[..40].to_owned(),
        |work| work.run.cancel_requested = true,
    ];
    for change in changes {
        let mut work = work(Stage::Change, &[]);
        change(&mut work);
        let harness = Setup::default().build();
        assert_eq!(harness.fail(&work).await, RuntimeError::NotReady);
        assert_eq!(harness.started.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn cancelled_work_does_not_start() {
    let (ctx, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let harness = Setup::default().build();
    let ended = harness.run(&ctx, &perform(&work(Stage::Change, &[]))).await;
    assert_eq!(ended, Err(RuntimeFailure(RuntimeError::Cancelled)));
    assert_eq!(harness.started.load(Ordering::Relaxed), 0);
}

/// What the end cuts short, here Git while it prepares the workspace, is no tool that failed.
#[tokio::test]
async fn a_round_that_ends_while_its_workspace_is_prepared_says_what_ended_it() {
    let harness = Setup::default().build();
    let mut work = work(Stage::Change, &[]);
    let (ctx, cancel) = Ctx::background().with_cancel();
    let hooks = Hooks { started: Some(Box::new(move |_| cancel.cancel())), ..Hooks::default() };
    let cancelled = harness.runner.run(&ctx, &perform(&work), hooks).await;
    assert_eq!(cancelled, Err(RuntimeFailure(RuntimeError::Cancelled)));
    // The allowance may end at any moment of the preparation; work that began before it is interrupted.
    for remaining_ms in 1..=12 {
        work.remaining_ms = remaining_ms.into();
        match harness.run(&Ctx::background(), &perform(&work)).await {
            Ok(RoundResult::Work(result)) => assert_eq!(result.interrupted, Some(true)),
            ended => assert_eq!(ended, Err(RuntimeFailure(RuntimeError::BudgetExhausted))),
        }
    }
    assert_eq!(harness.left(), Vec::<String>::new());
}

#[tokio::test]
async fn a_round_tells_each_step_and_a_caller_that_fails_to_take_it_changes_no_result() {
    let work = work(Stage::Change, &[answer_check()]);
    let harness = Setup::default().build().follow(
        &work,
        [action(|turn| {
            turn.write("answer.txt", "after");
            change("Changed.")
        })],
    );
    let told = Arc::new(Mutex::new(Vec::new()));
    let phases = told.clone();
    let phase = move |phase| {
        phases.lock().unwrap().push(phase);
        panic!("the report failed");
    };
    let hooks = Hooks { phase: Some(Box::new(phase)), ..Hooks::default() };
    let ended = harness.runner.run(&Ctx::background(), &perform(&work), hooks).await;
    let Ok(RoundResult::Work(result)) = ended else { panic!("the round has no work result: {ended:?}") };
    assert_eq!(result.interrupted, None);
    assert_matches(&result.candidate, json!({"checks": [{"status": "passed"}]}));
    assert_eq!(*told.lock().unwrap(), [Phase::Modifying, Phase::Checking]);
}
