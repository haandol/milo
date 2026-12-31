//! The session's one job: what is known about it, and what stops it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use base::system_now;
use cruntime::{
    Nullable, RuntimeError, RuntimeObservation, RuntimeObservationPhase as Phase, RuntimeObservationState as State,
    RuntimeObservationUpload,
};
use ctx::{CancelGuard, Ctx};
use rt_process::watch::Watch;
use rt_task::Outcome;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

/// The session's one job, from its start for the session's whole life.
pub(crate) struct Slot {
    /// The fingerprint of the start that made it.
    pub fingerprint: String,
    /// What the job's work runs under; [`Slot::stop`] ends it.
    pub ctx: Ctx,
    /// The work's running model process and its quiet time; a stall order stops the process through this.
    pub watch: Watch,
    cancel: CancelGuard,
    progress: Mutex<Progress>,
    /// Whether the job used up the time or the tokens left in its allowance.
    exhausted: AtomicBool,
    /// Cancelled once nothing of the job runs any more, its last journal write included.
    ended: CancellationToken,
}

struct Progress {
    observation: RuntimeObservation,
    /// When the work started.
    active_since: Option<Instant>,
}

impl Progress {
    fn mark_unknown(&mut self) {
        self.observation.state = State::Unknown;
        self.observation.error = Some(RuntimeError::OutcomeUnknown);
    }
}

impl Slot {
    /// The job of a start, which has not begun.
    pub fn new(fingerprint: String, observation: RuntimeObservation) -> Slot {
        let (ctx, cancel) = Ctx::background().with_cancel();
        Slot {
            fingerprint,
            ctx,
            watch: Watch::default(),
            cancel,
            progress: Mutex::new(Progress { observation, active_since: None }),
            exhausted: AtomicBool::new(false),
            ended: CancellationToken::new(),
        }
    }

    /// The job of an earlier process, which nothing runs any more. When its journal does not state a confirmed end, how
    /// it ended is unknown.
    pub fn restored(fingerprint: String, mut observation: RuntimeObservation) -> Slot {
        if !is_terminal(observation.state) || !observation.terminated {
            if let (false, Some(started_at)) = (observation.terminated, observation.started_at) {
                observation.active_ms = observation.active_ms.max(system_now().saturating_sub(started_at));
            }
            observation.state = State::Unknown;
            observation.error = Some(RuntimeError::OutcomeUnknown);
        }
        let slot = Slot::new(fingerprint, observation);
        slot.ended.cancel();
        slot
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What a status read answers: the observation with the active time so far, and with the quiet time while a model
    /// process waits.
    pub fn observation(&self) -> RuntimeObservation {
        let progress = self.progress();
        let mut observation = progress.observation.clone();
        observation.quiet_ms = None;
        if !observation.terminated {
            if let Some(since) = progress.active_since {
                let active = since.elapsed().as_nanos().div_ceil(1_000_000);
                observation.active_ms = observation.active_ms.max(active as i64);
            }
            observation.quiet_ms = self.watch.quiet().map(|quiet| quiet.as_millis() as i64);
        }
        observation
    }

    /// What the journal keeps: the observation without the reported step, which is display only and no evidence of a
    /// recovery.
    pub fn recorded(&self) -> RuntimeObservation {
        RuntimeObservation { phase: Nullable::Absent, ..self.progress().observation.clone() }
    }

    /// Whether the slot holds exactly this job with this input.
    pub fn is_for(&self, work_id: &str, input_digest: &str) -> bool {
        let observation = &self.progress().observation;
        observation.work_id == work_id && observation.input_digest == input_digest
    }

    /// Whether the end of the work is proven.
    pub fn is_terminated(&self) -> bool {
        self.progress().observation.terminated
    }

    /// Whether the job runs, uploads or did not reach a final state with a proven end.
    pub fn is_busy(&self) -> bool {
        let observation = &self.progress().observation;
        !observation.terminated || !is_terminal(observation.state)
    }

    /// Whether the slot holds another job than `work_id` whose end is confirmed. A job that still runs, or whose outcome
    /// is unknown, is not finished.
    pub async fn is_finished_other(&self, work_id: &str) -> bool {
        {
            let observation = &self.progress().observation;
            if observation.work_id == work_id || !is_terminal(observation.state) {
                return false;
            }
        }
        // The job's last journal write may still change its outcome to unknown.
        self.wait_ended().await;
        let observation = &self.progress().observation;
        observation.terminated && observation.state != State::Unknown
    }

    /// Stops the job's work.
    pub fn stop(&self) {
        self.cancel.cancel();
    }

    /// Stops the job's work because its allowance is used up.
    pub fn exhaust(&self) {
        self.exhausted.store(true, Ordering::SeqCst);
        self.stop();
    }

    pub fn is_exhausted(&self) -> bool {
        self.exhausted.load(Ordering::SeqCst)
    }

    /// Records that the work started at this Unix time in milliseconds; its active time counts from now. Answers whether
    /// it had not started before.
    pub fn begin(&self, at: i64) -> bool {
        let mut progress = self.progress();
        if progress.active_since.is_some() {
            return false;
        }
        progress.active_since = Some(Instant::now());
        progress.observation.started_at = Some(at);
        progress.observation.state = State::Running;
        true
    }

    /// Keeps the step the running work reports, for status reads to answer.
    pub fn report(&self, phase: Phase) {
        let observation = &mut self.progress().observation;
        if !observation.terminated && observation.state == State::Running {
            observation.phase = phase.into();
        }
    }

    /// Records how the work ended. Its state stays what it was until [`Slot::complete`]; that of a work whose end is not
    /// proven is unknown for good.
    pub fn conclude(&self, outcome: &Outcome) {
        let observation = &mut self.progress().observation;
        observation.active_ms = outcome.active_ms;
        observation.terminated = outcome.terminated;
        if outcome.terminated {
            observation.error = outcome.error;
            observation.completed_at = Some(system_now());
        } else {
            observation.error = Some(RuntimeError::OutcomeUnknown);
            observation.state = State::Unknown;
        }
    }

    /// Makes the ended job's state final, now that the upload of its output is confirmed.
    pub fn complete(&self, upload: RuntimeObservationUpload) {
        let observation = &mut self.progress().observation;
        observation.upload = Some(upload);
        observation.state = match observation.error {
            None => State::Succeeded,
            Some(RuntimeError::Cancelled) => State::Cancelled,
            Some(_) => State::Failed,
        };
    }

    /// Records that the job's outcome is not known.
    pub fn mark_unknown(&self) {
        self.progress().mark_unknown();
    }

    /// Records that the job's outcome is not known unless the end of its work is proven.
    pub fn give_up(&self) {
        let mut progress = self.progress();
        if !progress.observation.terminated {
            progress.mark_unknown();
        }
    }

    /// The job has ended when the guard is dropped.
    pub fn running(&self) -> DropGuard {
        self.ended.clone().drop_guard()
    }

    /// Waits until nothing of the job runs any more.
    pub async fn wait_ended(&self) {
        self.ended.cancelled().await;
    }
}

/// Whether a job's state is final.
fn is_terminal(state: State) -> bool {
    match state {
        State::Succeeded | State::Failed | State::Cancelled | State::Unknown => true,
        State::Starting | State::Running => false,
    }
}
