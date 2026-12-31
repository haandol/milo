//! What follows the runs of a recorded call: each follower answers in turn as it was recorded, and writes what it wrote.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{CheckResult, FileChange, Run, RunAttempt, RunImprovement, RunPullReview, Usage};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value};
use ports::{Lifecycle, ModelCallRound};
use pull_tasks::{PullTaskExecutor, PullTaskOutcome};
use replaytest::{RenamedIds, World};
use runs::{ExecutionEnd, RunFollower};
use serde::Deserialize;
use store::atomic;

use crate::comparison::compare;
use crate::ports::{Notes, Turns, tell, write};
use crate::recording::{Call, HookCall};

/// The followers and the pull request task executor of a recorded call.
pub struct RecordedFollowers {
    turns: Turns<HookCall>,
    /// The followers there were; the others are what a service without them does.
    present: HashSet<String>,
    world: Arc<World>,
    /// The index of the records before the call.
    before: usize,
    /// The followers called, each as `follower id`.
    called: Mutex<Vec<String>>,
    /// The outcomes the executor answered, each with the recorded object.
    outcomes: Mutex<Vec<(PullTaskOutcome, Object)>>,
}

impl RecordedFollowers {
    pub fn new(call: &Call, world: Arc<World>, notes: Arc<Notes>) -> RecordedFollowers {
        RecordedFollowers {
            turns: Turns::new(call.replay.hooks.clone(), notes),
            present: call.replay.present.iter().cloned().collect(),
            world,
            before: call.case.before,
            called: Mutex::default(),
            outcomes: Mutex::default(),
        }
    }

    pub fn has_executor(&self) -> bool {
        self.present.contains("pullTasks")
    }

    pub fn called(&self) -> Vec<String> {
        self.called.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The outcome as it was recorded, with its members in that order.
    pub fn outcome_object(&self, outcome: &PullTaskOutcome) -> Object {
        let outcomes = self.outcomes.lock().unwrap_or_else(PoisonError::into_inner);
        let answered = outcomes.iter().rev().find(|(answered, _)| answered == outcome);
        answered.expect("an outcome the executor answered").1.clone()
    }

    fn next(&self, hook: &str, id: &str) -> Result<&HookCall> {
        self.called.lock().unwrap_or_else(PoisonError::into_inner).push(format!("{hook} {id}"));
        self.turns.next(hook)
    }

    /// Compares the records with those the follower started from, when it wrote, and answers how the recorded ids read here.
    async fn ids_at(&self, call: &HookCall) -> Option<RenamedIds> {
        let (ids, differences) = compare(&self.world, self.before, call.before?).await;
        for difference in differences {
            self.turns.notes.note(format!("before {}: {difference}", call.hook));
        }
        Some(ids.reversed())
    }

    /// The follower's answer: the time it came at, what it wrote and audited, and its failure.
    async fn finish(&self, call: &HookCall, ids: Option<RenamedIds>) -> Result<()> {
        if let Some(now) = call.now {
            self.world.time.set(now);
        }
        if let Some(ids) = ids {
            write(&self.world.table, &call.writes, &ids).await;
            let store = &*self.world.store;
            for audit in &call.audits {
                let target = &ids.applied(&audit.target_id);
                let audited = atomic(store, &self.world.ctx, |ctx| async move {
                    store.audit(&ctx, &audit.project_id, &audit.actor_id, &audit.action, target, audit.at)
                });
                audited.await?;
            }
        }
        call.failed.error().map_or(Ok(()), Err)
    }

    async fn answer(&self, call: &HookCall) -> Result<()> {
        let ids = self.ids_at(call).await;
        self.finish(call, ids).await
    }

    /// Tells the follower, when there was one.
    async fn tell(&self, hook: &str, id: &str) -> Result<()> {
        if !self.present.contains(hook) {
            return Ok(());
        }
        self.answer(self.next(hook, id)?).await
    }
}

#[async_trait]
impl RunFollower for RecordedFollowers {
    async fn change_ended(&self, _: &Ctx, run: &Run) -> Result<()> {
        self.tell("onChange", &run.id).await
    }

    async fn benchmark_ended(&self, _: &Ctx, run: &Run) -> Result<()> {
        self.tell("onBenchmark", &run.id).await
    }

    async fn pull_task_ended(&self, _: &Ctx, run: &Run) -> Result<()> {
        self.tell("onPullTask", &run.id).await
    }

    async fn evaluate_improvement(&self, _: &Ctx, run_id: &str) -> Result<()> {
        ensure(self.present.contains("onImprovementEvaluation"), Code::NotReady)?;
        self.tell("onImprovementEvaluation", run_id).await
    }

    async fn before_retry(&self, _: &Ctx, run: &Run) -> Result<bool> {
        if !self.present.contains("beforeRetry") {
            return Ok(true);
        }
        let call = self.next("beforeRetry", &run.id)?;
        self.answer(call).await?;
        Ok(call.answer.truthy())
    }

    fn execution_ended(&self, run: &Run, end: ExecutionEnd) {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(rename_all = "camelCase")]
        struct End {
            started: Option<f64>,
            earlier_rounds: f64,
            ended: bool,
            first_end: bool,
        }
        if !self.present.contains("onEnded") {
            return;
        }
        let Ok(call) = self.next("onEnded", &run.id) else { return };
        let recorded: End = jsjson::from_value(call.args.clone().into()).expect("a recorded end");
        let ExecutionEnd { started, earlier_rounds, ended, first_end } = end;
        let end = End { started, earlier_rounds, ended, first_end };
        self.turns.notes.same(&format!("the end of {}", run.id), end, recorded);
    }

    async fn round_recorded(&self, _: &Ctx, run: &Run, round: ModelCallRound) -> Result<()> {
        if !self.present.contains("onRound") {
            return Ok(());
        }
        let call = self.next("onRound", &run.id)?;
        let recorded = call.args.object("round").expect("the traced round");
        let recorded = (recorded.text("workId"), recorded.array("calls").map_or(0, <[Value]>::len));
        self.turns.notes.same("the traced round", (round.work_id, round.calls.len()), recorded);
        self.answer(call).await
    }

    async fn review_collected(&self, _: &Ctx, round: ModelCallRound) -> Result<()> {
        self.tell("onReviewCollected", &round.work_id).await
    }
}

#[async_trait]
impl PullTaskExecutor for RecordedFollowers {
    async fn run(&self, ctx: &Ctx, run: &Run, lifecycle: &Lifecycle) -> Result<PullTaskOutcome> {
        let call = self.next("pullTasks", &run.id)?;
        // The recorded records are those before the lifecycle's own writes.
        let ids = self.ids_at(call).await;
        let told = tell(ctx, &self.turns.notes, &call.events, lifecycle).await;
        let finished = self.finish(call, ids).await;
        told?;
        finished?;
        let outcome = outcome(&call.answer);
        let object = call.answer.as_object().expect("a task's answer").clone();
        self.outcomes.lock().unwrap_or_else(PoisonError::into_inner).push((outcome.clone(), object));
        Ok(outcome)
    }
}

/// The recorded answer of the executor.
fn outcome(answer: &Value) -> PullTaskOutcome {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Outcome {
        checks: Option<Vec<CheckResult>>,
        pull_review: Option<RunPullReview>,
        model: Option<String>,
        tool_version: Option<String>,
        usage: Option<Usage>,
        changes: Option<Vec<FileChange>>,
        rounds: Option<f64>,
        improvement: Option<RunImprovement>,
        attempts: Option<Vec<RunAttempt>>,
    }
    let answer: Outcome = jsjson::from_value(answer.clone()).expect("a task's answer");
    PullTaskOutcome {
        checks: answer.checks.unwrap_or_default(),
        pull_review: answer.pull_review,
        model: answer.model,
        tool_version: answer.tool_version,
        usage: answer.usage,
        changes: answer.changes,
        rounds: answer.rounds,
        improvement: answer.improvement,
        attempts: answer.attempts,
    }
}
