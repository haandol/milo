use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use ctx::Ctx;
use domain::{Code, fail};
use jsjson::Value;
use platform::random_uuid;
use ports::{InfrastructureFailure, WorkDetached};

use crate::{Assessment, Case, Gate, World, read};

/// The reviews that the validation of a policy asks the runner for. Each starts an execution, or follows the one an earlier
/// step left running. It goes on until the gate opens and is then answered as the recorded test's were, in order. A step
/// that ends before leaves it running.
pub struct Reviews {
    pub gate: Gate,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    answers: VecDeque<Value>,
    started: Vec<String>,
    followed: Vec<String>,
}

impl Reviews {
    /// Answers the reviews of the world's runner with the recorded test's.
    pub fn of(world: &World, case: &Case) -> Arc<Reviews> {
        let answers = case.asked("runner", "assess").filter_map(|asked| asked.answered()).cloned().collect();
        let state = Mutex::new(State { answers, ..State::default() });
        let reviews = Arc::new(Reviews { gate: Gate::closed(), state });
        let asked = reviews.clone();
        world.runner.assessed.wait(move |review| {
            let reviews = asked.clone();
            async move { reviews.review(review).await.map(read) }
        });
        reviews
    }

    fn state<T>(&self, use_it: impl FnOnce(&mut State) -> T) -> T {
        use_it(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The executions started, in order.
    pub fn started(&self) -> Vec<String> {
        self.state(|state| state.started.clone())
    }

    /// The executions that later steps followed, in order.
    pub fn followed(&self) -> Vec<String> {
        self.state(|state| state.followed.clone())
    }

    async fn review(&self, Assessment { ctx, lifecycle, .. }: Assessment) -> Result<Value> {
        if let Some(execution) = lifecycle.attach {
            if !self.state(|state| state.started.contains(&execution)) {
                return Err(InfrastructureFailure::new(Code::NotReady).into());
            }
            self.state(|state| state.followed.push(execution));
        } else {
            ctx.check()?;
            let execution = random_uuid()?;
            if let Some(callbacks) = &lifecycle.callbacks {
                callbacks.waiting(&ctx).await?;
                callbacks.started(&ctx, &execution).await?;
            }
            self.state(|state| state.started.push(execution));
        }
        let detach = lifecycle.detach.unwrap_or_else(Ctx::background);
        tokio::select! {
            biased;
            () = self.gate.passed() => self.state(|state| state.answers.pop_front()).map_or_else(|| fail(Code::ToolUnavailable), Ok),
            _ = detach.done() => Err(WorkDetached.into()),
            _ = ctx.done() => fail(Code::Cancelled),
        }
    }
}
