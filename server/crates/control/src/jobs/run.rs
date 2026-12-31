//! Running an admitted job.

use std::sync::Arc;

use async_trait::async_trait;
use automation::{ProgressRecorder, ValidationProgress, ValidationStep};
use base::Result;
use cstore::{ControlJob, ControlJobState};
use ctx::Ctx;
use domain::{Code, code_of, ensure};
use jsjson::Value;
use ports::WorkDetached;
use records::{Entry, put, required};
use store::atomic;

use crate::jobs::standing::authorize;
use crate::jobs::{ActiveJob, Jobs};
use crate::recovery::recovered;

/// Whether the stored job is still the running one that `known` is.
fn is_running_as(stored: &ControlJob, known: &ControlJob) -> bool {
    stored.state == ControlJobState::Running && stored.revision == known.revision
}

impl Jobs {
    /// Runs the job and takes it out of the active ones. When its outcome cannot be recorded, it is abandoned and this
    /// process admits no more.
    pub(super) async fn run(self: Arc<Self>, ctx: Ctx, job: Arc<ActiveJob>, claimed: Arc<Entry<ControlJob>>) {
        let ran = recovered(self.execute(&ctx, &job)).await;
        let id = &claimed.value.id;
        let mut state = self.state();
        if let Err(error) = ran {
            job.abandon();
            state.uncertain.insert(id.clone(), claimed.clone());
            state.fail(&error);
        }
        state.active.remove(id);
    }

    async fn execute(self: &Arc<Self>, ctx: &Ctx, active: &Arc<ActiveJob>) -> Result<()> {
        let job = active.record();
        let performed = recovered(Box::pin(self.perform(ctx, active, &job.value))).await;
        let Some(performed) = performed.transpose() else {
            active.abandon();
            self.state().uncertain.insert(job.value.id.clone(), job);
            return Ok(());
        };
        // The pass ended while the validation's review goes on; the next pass continues it.
        let is_detached = performed.as_ref().is_err_and(|error| error.has::<WorkDetached>());
        if active.is_abandoned() || is_detached {
            return Ok(());
        }
        let (state, result, error) = match performed {
            Ok(result) => (ControlJobState::Completed, result, None),
            Err(error) => match code_of(&error) {
                Code::OutcomeUnknown => (ControlJobState::Unknown, Value::Null, Some(Code::OutcomeUnknown)),
                code => (ControlJobState::Failed, Value::Null, Some(code)),
            },
        };
        let (store, result) = (&*self.context.store, &result);
        let recording = atomic(store, ctx, |ctx| async move {
            let current = required::<ControlJob>(&ctx, store, &job_id(active)).await?;
            if active.is_abandoned() || !is_running_as(&current.value, &active.record().value) {
                return Ok(());
            }
            let now = self.context.now();
            let ended = current.object().clone().with("result", result.clone());
            let ended = ended.with("error", Value::or_null(error.map(Code::as_str)));
            let ended = ended.with("state", state.as_str()).with("completedAt", now).with("updatedAt", now);
            put::<ControlJob>(&ctx, store, ended, current.value.revision).await.map(|_| ())
        });
        recording.await
    }

    /// Runs the job's operation for its actor; None when this process let the job go before it began.
    async fn perform(
        self: &Arc<Self>,
        ctx: &Ctx,
        active: &Arc<ActiveJob>,
        job: &ControlJob,
    ) -> Result<Option<Value>> {
        let actor = self.context.user(ctx, &job.actor_id).await?;
        authorize(ctx, &self.context, job).await?;
        if self.is_stopping() || active.is_abandoned() {
            return Ok(None);
        }
        let step = ValidationStep {
            progress: progress_of(job),
            detach: Some(active.detach.clone()),
            recorder: Arc::new(JobProgress { jobs: self.clone(), job: active.clone() }),
        };
        self.actions.perform(ctx, &actor, job, &step).await.map(Some)
    }

    /// Records the job's outcome as unknown while it still runs as this process knew it.
    pub(super) async fn mark_unknown(&self, ctx: &Ctx, known: &Entry<ControlJob>) -> Result<()> {
        let (store, id) = (&*self.context.store, &*known.value.id);
        let marking = atomic(store, ctx, |ctx| async move {
            let current = required::<ControlJob>(&ctx, store, id).await?;
            if !is_running_as(&current.value, &known.value) {
                return Ok(());
            }
            let unknown = current.object().clone().with("state", ControlJobState::Unknown.as_str());
            let unknown = unknown.with("result", Value::Null).with("error", Code::OutcomeUnknown.as_str());
            let unknown = unknown.with("completedAt", Value::Null).with("updatedAt", self.context.now());
            put::<ControlJob>(&ctx, store, unknown, current.value.revision).await.map(|_| ())
        });
        marking.await?;
        self.state().uncertain.remove(id);
        Ok(())
    }
}

fn job_id(active: &ActiveJob) -> String {
    active.record().value.id.clone()
}

/// What an earlier pass recorded of a validation.
fn progress_of(job: &ControlJob) -> Option<ValidationProgress> {
    let progress = job.progress.get()?.clone();
    Some(ValidationProgress {
        rows: progress.rows,
        used: progress.used,
        work_id: progress.work_id,
        since: progress.since,
        consumed: progress.consumed,
    })
}

/// Records a validation's progress on its job, whose next write expects that revision.
struct JobProgress {
    jobs: Arc<Jobs>,
    job: Arc<ActiveJob>,
}

#[async_trait]
impl ProgressRecorder for JobProgress {
    async fn record(&self, ctx: &Ctx, progress: &ValidationProgress) -> Result<()> {
        let context = &self.jobs.context;
        let (store, known) = (&*context.store, &self.job.record().value);
        let recording = atomic(store, ctx, |ctx| async move {
            let current = required::<ControlJob>(&ctx, store, &known.id).await?;
            ensure(!self.job.is_abandoned() && is_running_as(&current.value, known), Code::Conflict)?;
            let progressed = current.object().clone().with("progress", progress.object());
            let progressed = progressed.with("updatedAt", context.now());
            put(&ctx, store, progressed, current.value.revision).await
        });
        let recorded = recording.await?;
        self.job.set_record(recorded);
        Ok(())
    }
}
