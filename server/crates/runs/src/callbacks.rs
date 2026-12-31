//! What the runner tells the run whose work it runs, and asks it before that work starts.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunStatus};
use ctx::Ctx;
use domain::{Code, ensure};
use ports::{Allowance, Lifecycle, ModelCallRound, StepCallbacks};
use records::Entry;
use reviewtier::is_workflow_run;
use rules::budget::{ended_active_time, run_budget, token_limit, tokens};
use runs_results::used_allowance;
use store::atomic;

use crate::execution::Segment;
use crate::runner_run::runner_run;
use crate::support::modifies_pull;
use crate::values;

/// The callbacks of one piece of isolated work of a run.
///
/// While the runner has no free worker the run is parked as queued in stage `worker_waiting`: its active time stops, the
/// round it was about to start is handed back until it really starts, and it keeps its place and repository write reservation
/// so it can start without a new claim.
pub(crate) struct WorkCallbacks {
    pub segment: Arc<Segment>,
    /// The run's stage while the work runs.
    pub stage: &'static str,
    pub work: Work,
    /// Set while the work is parked: whether it handed its round back.
    pub parked: Mutex<Option<bool>>,
}

/// What the callbacks are for.
pub(crate) enum Work {
    Round {
        /// Whether the round counts in the allowance.
        is_counted: bool,
        /// The harness instructions the runner receives with the run.
        harness: String,
    },
    PullTask,
}

impl WorkCallbacks {
    /// The lifecycle of the work: it reports to these callbacks, ends with the segment's step, and follows the execution
    /// `attach` that an earlier step started.
    pub(crate) fn lifecycle(self, attach: Option<String>) -> Lifecycle {
        let step = &self.segment.step;
        Lifecycle { detach: step.detach.clone(), glance: step.glance, attach, callbacks: Some(Arc::new(self)) }
    }

    fn parked(&self) -> Option<bool> {
        *self.parked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn park(&self, parked: Option<bool>) {
        *self.parked.lock().unwrap_or_else(PoisonError::into_inner) = parked;
    }

    /// Whether the run counted the round it is about to start already.
    fn counted_round(&self, run: &Run) -> bool {
        match &self.work {
            Work::Round { is_counted, .. } => *is_counted,
            Work::PullTask => modifies_pull(run.kind) && run.rounds > 0.0,
        }
    }

    /// Checks what stops a workflow round before anything of it is taken back, so a model that never starts is charged neither
    /// a round nor active time.
    async fn check_start(&self) -> Result<()> {
        let Segment { runs, ctx, run_id, .. } = &*self.segment;
        if let Work::Round { .. } = self.work {
            let observed = runs.required_run(ctx, run_id).await?;
            runs.check_admission(ctx, &observed, false).await?;
            runs.check_current_source(ctx, &observed.value).await?;
        }
        ensure(!self.segment.execution.is_aborted(), Code::Cancelled)
    }

    /// Records, in one transaction that checks the admission again, that the work starts as the execution. Work that never
    /// waited must still be running. Parked work must still be the parked one, and takes back its running state, its active
    /// time and, within the allowance, the round it handed back.
    async fn record_start(&self, work_id: &str) -> Result<Entry<Run>> {
        let Segment { runs, ctx, run_id, .. } = &*self.segment;
        let parked = self.parked();
        let recording = atomic(&*runs.context.store, ctx, |ctx| async move {
            let run = runs.required_run(&ctx, run_id).await?;
            runs.check_admission(&ctx, &run, false).await?;
            let mut started = run.object().clone();
            let now = runs.now();
            if let Some(takes_round) = parked {
                let is_parked = run.value.status == RunStatus::Queued && run.value.stage == "worker_waiting";
                ensure(is_parked, Code::Conflict)?;
                let mut rounds = run.value.rounds;
                if takes_round {
                    let used = used_allowance(&ctx, &runs.context, &run.value).await?;
                    ensure(used.rounds < run_budget(&run.value).limits.rounds, Code::BudgetExhausted)?;
                    rounds += 1.0;
                }
                started
                    .set("status", RunStatus::Running.as_str())
                    .set("stage", self.stage)
                    .set("activeSince", now)
                    .set("rounds", rounds);
            } else {
                ensure(run.value.status == RunStatus::Running, Code::Conflict)?;
                if work_id.is_empty() {
                    return Ok(run);
                }
            }
            if !work_id.is_empty() {
                started.set("workId", work_id);
            }
            runs.put_run(&ctx, started.with("updatedAt", now), run.value.revision).await
        });
        recording.await
    }
}

#[async_trait]
impl StepCallbacks for WorkCallbacks {
    async fn waiting(&self, _ctx: &Ctx) -> Result<()> {
        let Segment { runs, ctx, run_id, timer, .. } = &*self.segment;
        let parking = atomic(&*runs.context.store, ctx, |ctx| async move {
            let current = runs.required_run(&ctx, run_id).await?;
            runs.check_admission(&ctx, &current, false).await?;
            let run = &current.value;
            ensure(run.status == RunStatus::Running, Code::Conflict)?;
            let hands_back_round = self.counted_round(run);
            let now = runs.now();
            let parked = ended_active_time(current.object().clone(), run, now)
                .with("status", RunStatus::Queued.as_str())
                .with("stage", "worker_waiting")
                .with("rounds", if hands_back_round { run.rounds - 1.0 } else { run.rounds })
                .with("updatedAt", now);
            runs.put_run(&ctx, parked, run.revision).await?;
            Ok(hands_back_round)
        });
        let hands_back_round = parking.await?;
        self.park(Some(hands_back_round));
        timer.clear();
        Ok(())
    }

    async fn started(&self, _ctx: &Ctx, work_id: &str) -> Result<Allowance> {
        let Segment { runs, ctx, execution, timer, .. } = &*self.segment;
        self.check_start().await?;
        let started = self.record_start(work_id).await?;
        self.park(None);
        ensure(!execution.is_aborted(), Code::Cancelled)?;
        let run = match &self.work {
            Work::Round { harness, .. } => {
                ensure(is_workflow_run(started.value.kind), Code::Conflict)?;
                Some(runner_run(started.object(), harness))
            }
            Work::PullTask => None,
        };
        timer.arm(ctx, &started.value).await?;
        let used = used_allowance(ctx, &runs.context, &started.value).await?;
        Ok(Allowance { remaining_ms: run_budget(&started.value).limits.active_ms - used.active_ms, run })
    }

    /// The tokens left in the run's allowance: its token limit less what the allowance's runs recorded, never below zero;
    /// None when what they recorded is not known, which starts no work anyway (see
    /// [`tokens_left`](rules::budget::tokens_left)).
    async fn tokens(&self, ctx: &Ctx) -> Result<Option<f64>> {
        let Segment { runs, run_id, .. } = &*self.segment;
        let run = runs.required_run(ctx, run_id).await?.value;
        let listed = runs.listed_runs(ctx, Some(&run.project_id)).await?;
        let used = tokens(values(&listed), &run);
        Ok(used.map(|used| js::max(0.0, token_limit(&run_budget(&run).limits) - used)))
    }

    /// A run that ended, waits for its end to be confirmed, or names another execution sends nothing, so no execution starts
    /// for work whose stop or end is already recorded.
    async fn sending(&self, ctx: &Ctx, work_id: &str) -> Result<()> {
        let Segment { runs, run_id, .. } = &*self.segment;
        let current = runs.stored_run(ctx, run_id).await?.map(|run| run.value);
        let awaits = |run: Run| {
            run.status == RunStatus::Running && run.work_id.get().is_some_and(|recorded| recorded == work_id)
        };
        ensure(current.is_some_and(awaits), Code::Conflict)
    }

    fn model_calls(&self, round: ModelCallRound) {
        self.segment.report(round);
    }
}
