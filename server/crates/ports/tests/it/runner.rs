use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::{ModelCall, RuntimeCheckResult, RuntimeOutput, RuntimeResult, RuntimeReviewResult};
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::Object;
use ports::{
    Allowance, CollectedRounds, Lifecycle, ModelCallRound, Recovery, Runner, StepCallbacks, ToolReadiness,
    Unsupported, WorkResult, WorkspaceOwner,
};

/// A runner with nothing but what every runner has.
struct Bare;

#[async_trait]
impl Runner for Bare {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        Ok(ToolReadiness::default())
    }

    async fn perform(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<WorkResult> {
        fail(Code::NotReady)
    }

    async fn assess(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeReviewResult> {
        fail(Code::NotReady)
    }

    async fn check(&self, _: &Ctx, _: Object, _: &Lifecycle) -> Result<RuntimeCheckResult> {
        fail(Code::NotReady)
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        Ok(Recovery::default())
    }
}

#[tokio::test]
async fn a_runner_says_what_it_cannot_do_apart_from_what_failed() {
    let runner: Arc<dyn Runner> = Arc::new(Bare);
    let ctx = Ctx::background();
    let collected: CollectedRounds = Arc::new(|_, _| {});
    let owner = WorkspaceOwner { project_id: "p".into(), request_id: "r".into() };
    let failures = [
        runner.sweep(&ctx, &HashSet::new(), 1, collected.clone()).await.unwrap_err(),
        runner.observe(&ctx, "run", collected.clone()).await.unwrap_err(),
        runner.cancel(&ctx, "work", collected).await.unwrap_err(),
        runner.recorded_readiness(&ctx).await.unwrap_err(),
        runner.discard_workspace(&ctx, &owner, None).await.unwrap_err(),
    ];
    assert!(failures.iter().all(|error| error.has::<Unsupported>()), "{failures:?}");
    let failure = runner.check(&ctx, Object::new(), &Lifecycle::default()).await.unwrap_err();
    assert!(!failure.has::<Unsupported>());
}

/// A step that only answers what an execution may use.
struct Step;

#[async_trait]
impl StepCallbacks for Step {
    async fn started(&self, _: &Ctx, _: &str) -> Result<Allowance> {
        Ok(Allowance { remaining_ms: 5.0, run: None })
    }
}

#[tokio::test]
async fn a_step_sets_no_limit_and_refuses_nothing_unless_it_says_so() {
    let step: Arc<dyn StepCallbacks> = Arc::new(Step);
    let ctx = Ctx::background();
    step.waiting(&ctx).await.unwrap();
    step.sending(&ctx, "work").await.unwrap();
    assert_eq!(step.tokens(&ctx).await.unwrap(), None);
}

#[test]
fn a_round_names_the_results_model_and_has_no_calls_when_the_output_names_none() {
    let call = ModelCall { model: "m".into(), ..ModelCall::default() };
    let output = RuntimeOutput {
        result: Some(RuntimeResult { model: Some("m".into()), ..RuntimeResult::default() }),
        model_calls: Some(vec![call.clone()]),
        ..RuntimeOutput::default()
    };
    let round = ModelCallRound::of("work", &output, false);
    assert_eq!((round.model.as_deref(), round.calls.as_slice()), (Some("m"), [call].as_slice()));
    let without = ModelCallRound::of("work", &RuntimeOutput::default(), true);
    assert!(without.model.is_none() && without.calls.is_empty() && without.interrupted);
}
