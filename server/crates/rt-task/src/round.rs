//! One worker's round of work or probe, from its start to its settled outcome.

use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use base::{Result, err};
use cruntime::{Kind, Nullable, RuntimeError, RuntimeInput, RuntimeProbeReadiness};
use ctx::Ctx;
use rt_process::RuntimeFailure;
use rt_process::watch::{self, Wait};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};

use crate::worker::{Event, Worker};
use crate::{Message, Options, Order, Outcome, RoundHooks, Timing};

/// A round's input and whom it tells how it goes.
pub(crate) struct Work {
    pub input: RuntimeInput,
    pub hooks: Arc<dyn RoundHooks>,
}

/// The state of a worker's round or probe, which the loop in [`Round::settle`] alone changes.
pub(crate) struct Round {
    ctx: Ctx,
    options: Arc<Options>,
    timing: Timing,
    /// None for a probe.
    work: Option<Work>,
    worker: Worker,

    booted: bool,
    /// What the worker's probe found, once it reported it.
    readiness: Option<RuntimeProbeReadiness>,
    /// The hook's answer to the readiness, while it is awaited.
    gateway: Option<JoinHandle<Result<String>>>,
    run_sent: bool,
    started: Option<Instant>,
    /// The wait of the work's model process, mirrored on the hooks' watch.
    wait: Option<Wait>,
    /// What the worker reported; it proves nothing until the worker ended normally.
    reported: Option<Outcome>,

    /// Why the round was stopped first.
    failure: Option<RuntimeError>,
    aborted: bool,
    /// The worker's group was killed before it ended.
    forced: bool,

    startup: Option<Instant>,
    deadline: Option<Instant>,
    force: Option<Instant>,
    /// Set once the round was stopped.
    drain: Option<Instant>,
}

impl Round {
    /// Runs the work, or a probe without one, in a worker until its end is proven or a stopped worker had its time. The
    /// readiness is what the worker reported, whatever the outcome.
    pub async fn run(
        ctx: Ctx,
        options: Arc<Options>,
        timing: Timing,
        work: Option<Work>,
    ) -> (Outcome, Option<RuntimeProbeReadiness>) {
        let refused = |code| (Outcome { error: Some(code), terminated: true, ..Outcome::default() }, None);
        if ctx.is_ended() {
            return refused(RuntimeError::Cancelled);
        }
        let Ok(worker) = Worker::start(&options.worker) else { return refused(RuntimeError::ToolUnavailable) };
        let mut round = Round {
            ctx,
            options,
            timing,
            work,
            worker,
            booted: false,
            readiness: None,
            gateway: None,
            run_sent: false,
            started: None,
            wait: None,
            reported: None,
            failure: None,
            aborted: false,
            forced: false,
            startup: Some(Instant::now() + timing.startup),
            deadline: None,
            force: None,
            drain: None,
        };
        let ended = round.settle().await;
        round.finish(ended)
    }

    /// Follows the worker until it ended and answers whether that was a normal end, or false once a stopped worker's time
    /// is over.
    async fn settle(&mut self) -> bool {
        loop {
            // The end of the context comes before anything else, and the worker last: reading much from it must not hold up
            // a stop.
            tokio::select! {
                biased;
                _ = self.ctx.done(), if !self.aborted => {
                    self.aborted = true;
                    self.stop(RuntimeError::Cancelled);
                }
                () = at(self.startup) => {
                    self.startup = None;
                    self.stop(RuntimeError::ToolUnavailable);
                }
                () = at(self.deadline) => {
                    self.deadline = None;
                    self.stop(RuntimeError::BudgetExhausted);
                }
                () = at(self.force) => {
                    self.force = None;
                    self.forced = true;
                    self.worker.kill();
                }
                () = at(self.drain) => return false,
                gateway = answered(&mut self.gateway) => {
                    self.gateway = None;
                    self.hand_over(gateway);
                }
                event = self.worker.next() => match event {
                    Event::Message(Ok(message)) => self.handle(message),
                    Event::Message(Err(_)) => self.stop(RuntimeError::InvalidInput),
                    Event::Lost => self.stop(RuntimeError::ToolUnavailable),
                    Event::Ended(normal) => return normal,
                },
            }
        }
    }

    /// The round's outcome: what the worker reported when its end is the proof of it, and otherwise unknown.
    fn finish(self, normal: bool) -> (Outcome, Option<RuntimeProbeReadiness>) {
        self.end_wait();
        let elapsed = self.started.map_or(0, |started| started.elapsed().as_nanos().div_ceil(1_000_000) as i64);
        let reported = self.reported.unwrap_or_default();
        let active_ms = elapsed.max(reported.active_ms);
        let outcome = if normal && !self.forced && reported.terminated {
            Outcome { error: self.failure.or(reported.error), active_ms, ..reported }
        } else {
            Outcome { error: Some(RuntimeError::OutcomeUnknown), active_ms, ..Outcome::default() }
        };
        (outcome, self.readiness)
    }

    /// Asks the worker to stop, once; its group is killed when it does not end in time, and the round settles as unknown
    /// when even that is not proven within the termination grace. The first stop's code is the round's.
    fn stop(&mut self, code: RuntimeError) {
        self.failure.get_or_insert(code);
        if self.drain.is_none() {
            self.worker.send(&Order::Cancel);
            let now = Instant::now();
            self.force = Some(now + self.timing.force_after);
            self.drain = Some(now + self.timing.termination);
        }
    }

    /// Hands the model gateway to the worker, which starts the work.
    fn hand_over(&mut self, gateway: Result<String>) {
        match gateway {
            Err(error) => self.stop(RuntimeFailure::code_of(&error).unwrap_or(RuntimeError::ToolUnavailable)),
            Ok(_) if self.ctx.is_ended() || self.failure.is_some() || !self.worker.orders().connected() => {
                self.stop(RuntimeError::Cancelled);
            }
            Ok(base_url) => {
                self.run_sent = true;
                self.worker.send(&Order::Run { base_url: &base_url });
            }
        }
    }

    /// Applies one message of the worker's in the protocol's order; one out of it stops the round.
    fn handle(&mut self, message: Message) {
        match (message, &self.work) {
            (Message::Boot, work) if !self.booted => {
                self.booted = true;
                let input = work.as_ref().map(|work| &work.input);
                self.worker.send(&self.options.launch(input, Nullable::Absent));
            }
            (Message::Ready { readiness }, Some(work))
                if self.booted && self.readiness.is_none() && complete(&readiness) =>
            {
                self.readiness = Some(readiness.clone());
                if self.ctx.is_ended() || self.failure.is_some() {
                    return self.stop(RuntimeError::Cancelled);
                }
                let (ctx, hooks) = (self.ctx.clone(), work.hooks.clone());
                self.gateway = Some(tokio::spawn(async move { hooks.ready(&ctx, readiness).await }));
            }
            (Message::Started { at }, Some(work))
                if self.run_sent && self.started.is_none() && self.failure.is_none() =>
            {
                self.started = Some(Instant::now());
                self.startup = None;
                work.hooks.started(at);
                self.deadline = Some(Instant::now() + allowance(remaining(&work.input)));
            }
            // A worker shutting down after a stop may still report: only the end of a wait counts then.
            (Message::Phase { .. }, _) if self.failure.is_some() => {}
            (Message::Model { event }, _) if self.failure.is_some() => {
                if event == watch::Event::Idle {
                    self.end_wait();
                }
            }
            // Steps and model processes are reported only while the work runs.
            (Message::Phase { phase }, Some(work)) if self.running() => work.hooks.phase(phase),
            (Message::Model { event }, Some(_)) if self.running() => self.mirror(event),
            (Message::Completed { outcome }, _)
                if self.reported.is_none() && (outcome.result.is_none() || self.started.is_some()) =>
            {
                self.reported = Some(outcome);
            }
            (Message::Probed { readiness }, None) if self.booted && self.reported.is_none() => {
                self.readiness = Some(readiness);
                self.reported = Some(Outcome { terminated: true, ..Outcome::default() });
            }
            _ => self.stop(RuntimeError::InvalidInput),
        }
    }

    /// Whether the work started and has not reported its end.
    fn running(&self) -> bool {
        self.started.is_some() && self.reported.is_none()
    }

    /// Mirrors the worker's waiting model process on the hooks' watch: a stall order goes back to the worker, which stops
    /// the process only if it is still that quiet there.
    fn mirror(&mut self, event: watch::Event) {
        let Some(watch) = self.work.as_ref().and_then(|work| work.hooks.watch()) else { return };
        match event {
            watch::Event::Waiting => {
                let orders = self.worker.orders().clone();
                self.wait = Some(watch.begin(move |_, minimum| {
                    orders.send(&Order::Stall { quiet_ms: minimum.as_millis() as i64 });
                }));
            }
            watch::Event::Output => watch.output(),
            watch::Event::Idle => self.end_wait(),
        }
    }

    fn end_wait(&self) {
        if let Some(wait) = &self.wait {
            wait.end();
        }
    }
}

/// Waits until the instant; for ever without one.
async fn at(instant: Option<Instant>) {
    match instant {
        Some(instant) => sleep_until(instant).await,
        None => pending().await,
    }
}

/// Waits for the hook's answer; for ever while none is awaited.
async fn answered(gateway: &mut Option<JoinHandle<Result<String>>>) -> Result<String> {
    match gateway {
        Some(gateway) => gateway.await.unwrap_or_else(|_| Err(err!("the readiness hook panicked"))),
        None => pending().await,
    }
}

/// Whether the worker is ready for work.
fn complete(readiness: &RuntimeProbeReadiness) -> bool {
    let versions = [&readiness.codex, &readiness.adr_writer, &readiness.ontology_writer];
    readiness.runtime && versions.iter().all(|version| version.as_ref().is_some_and(|text| !text.is_empty()))
}

/// The input's budget in milliseconds.
fn remaining(input: &RuntimeInput) -> f64 {
    let budget = match input.kind {
        Kind::Perform => input.work.as_ref().map(|work| work.remaining_ms),
        _ => input.remaining_ms,
    };
    budget.unwrap_or(0.0)
}

/// The time a budget leaves, whole milliseconds and at least one. A timer holds at most 2^31-1 of them, far more than
/// the contract allows.
fn allowance(ms: f64) -> Duration {
    Duration::from_millis(ms.max(1.0).min(i32::MAX.into()) as u64)
}
