use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use cruntime::{ModelCall, RuntimeCheckResult, RuntimeReviewResult};
use ctx::Ctx;
use jsjson::{Object, Value};
use ports::{CollectedRounds, Lifecycle, ModelCallRound, Recovery, Runner, ToolReadiness, WorkResult};
use serde::Deserialize;

use super::recording::Asked;
use super::{Call, Recording};
use crate::failure;
use crate::source::read;

/// The recorded answers of a runner, each after what the runner told the step.
#[async_trait]
impl Runner for Recording {
    async fn readiness(&self, _: &Ctx) -> Result<ToolReadiness> {
        self.unrecorded("readiness")
    }

    async fn perform(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<WorkResult> {
        let answer = self.work(ctx, "perform", input, lifecycle).await?;
        let work_id = answer.as_object().map(|answer| answer.text("workId")).unwrap_or_default();
        Ok(WorkResult { result: read(answer), work_id })
    }

    async fn assess(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeReviewResult> {
        self.work(ctx, "assess", input, lifecycle).await.map(read)
    }

    async fn check(&self, ctx: &Ctx, input: Object, lifecycle: &Lifecycle) -> Result<RuntimeCheckResult> {
        self.work(ctx, "check", input, lifecycle).await.map(read)
    }

    async fn recover(&self, _: &Ctx, _: &HashSet<String>, _: CollectedRounds) -> Result<Recovery> {
        self.unrecorded("recover")
    }
}

impl Recording {
    async fn work(
        &self,
        ctx: &Ctx,
        operation: &'static str,
        input: Object,
        lifecycle: &Lifecycle,
    ) -> Result<Value> {
        let input = Value::from(input);
        let call = self.take(Asked::Runner, operation, &input)?;
        if let Err(failure) = self.tell(ctx, &call, lifecycle).await {
            self.arrive(&call);
            return Err(failure);
        }
        match self.bystander_answer(ctx, Asked::Runner, operation, &input, None).await {
            Some(answer) => answer,
            None => self.finish(&call).await,
        }
    }

    /// Tells the step what the recorded runner told it. A callback that fails ends the runner's call.
    async fn tell(&self, ctx: &Ctx, call: &Call, lifecycle: &Lifecycle) -> Result<()> {
        for event in &call.lifecycle {
            match (event.text("event").as_str(), &lifecycle.callbacks) {
                ("waiting", Some(step)) => step.waiting(ctx).await?,
                ("started", Some(step)) => {
                    let started = step.started(ctx, &event.text("workId")).await;
                    let answered = match &started {
                        Ok(allowance) => Value::from(allowance.remaining_ms),
                        Err(error) => failure(error).into(),
                    };
                    let recorded = if event.truthy("failure") { "failure" } else { "answer" };
                    let recorded = event.member(recorded);
                    if answered != *recorded {
                        self.note(format!("a start was answered {answered:?}, recorded {recorded:?}"));
                    }
                    started?;
                }
                ("started", None) => self.note("nobody was told of a start".to_owned()),
                ("modelCalls", Some(step)) => step.model_calls(round(event.member("round"))),
                _ => {}
            }
        }
        Ok(())
    }
}

fn round(value: &Value) -> ModelCallRound {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Round {
        work_id: String,
        model: Option<String>,
        calls: Vec<ModelCall>,
        interrupted: bool,
    }
    let Round { work_id, model, calls, interrupted } = read(value.clone());
    ModelCallRound { work_id, model, calls, interrupted }
}
