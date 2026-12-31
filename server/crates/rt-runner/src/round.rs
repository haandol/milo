//! One round in progress: its limits, what it runs with, and what it observed outside the candidate.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Duration;

use base::Result;
use cruntime::{
    Candidate, Check, FactoryVerificationOutput, FactoryVerificationOutputCheckStatus as CheckStatus, Kind,
    RuntimeError, RuntimeInput, RuntimeObservationPhase, RuntimeWorkInput, RuntimeWorkInputPhase,
    RuntimeWorkResult, RuntimeWorkResultRateLimits, RuntimeWorkResultUsage, RuntimeWorkResultWorkspace,
};
use ctx::Ctx;
use domain::{DevelopmentCheck, Stage};
use rt_process::watch::Watch;
use rt_sandbox::sandbox::Tools;
use tokio::time::Instant;

use crate::failure::failure;
use crate::hooks::Steps;
use crate::runner::{Options, RoundResult};

pub(crate) type Phase<'a> = &'a (dyn Fn(RuntimeObservationPhase) + Send + Sync);

pub(crate) struct Round<'a> {
    pub options: &'a Options,
    now: &'a (dyn Fn() -> f64 + Send + Sync),
    /// The task root.
    pub root: &'a Path,
    /// The round's end on the runner's clock, in milliseconds.
    deadline: f64,
    phase: Option<Phase<'a>>,
    pub watch: Option<Watch>,
    /// The checks the input registers. A workflow step's copy of one runs within the limit the registered one declares.
    pub registered: &'a [Check],
    /// The language tools this round installed; every later process of the round runs with them.
    pub tools: Option<Tools>,
    /// The steps around the model work.
    pub steps: Steps,
    /// Codex may have run in this round and `afterRun` has not run yet.
    pub after_run_due: bool,
    pub rate_limits: Option<RuntimeWorkResultRateLimits>,
    /// How a modifying round got its workspace; None before it was opened, and for every other round.
    pub cache: Option<RuntimeWorkResultWorkspace>,
    /// A baseline run's factory-definition verification, done before its import.
    pub factory: Option<FactoryVerificationOutput>,
}

/// The phase of a change run an input works; pull request rounds and improvement points send none and build. Other kinds
/// have no phase.
pub(crate) fn change_phase(work: &RuntimeWorkInput) -> Option<RuntimeWorkInputPhase> {
    (work.run.kind == Stage::Change).then(|| work.phase.unwrap_or(RuntimeWorkInputPhase::Build))
}

/// A time in milliseconds as the input states it: never negative, and as long as a duration can be.
pub(crate) fn milliseconds(time: f64) -> Duration {
    Duration::from_nanos((time * 1e6) as u64)
}

impl<'a> Round<'a> {
    pub fn new(
        options: &'a Options,
        now: &'a (dyn Fn() -> f64 + Send + Sync),
        root: &'a Path,
        input: &'a RuntimeInput,
        deadline: f64,
        phase: Option<Phase<'a>>,
        watch: Option<Watch>,
    ) -> Round<'a> {
        let registered = match input.kind {
            Kind::Check => input.checks.as_deref(),
            _ => input.work.as_ref().map(|work| &*work.run.profile.checks),
        };
        Round {
            options,
            now,
            root,
            deadline,
            phase,
            watch,
            registered: registered.unwrap_or_default(),
            tools: None,
            steps: Steps::of(input),
            after_run_due: false,
            rate_limits: None,
            cache: None,
            factory: None,
        }
    }

    /// Carries the round and what follows it.
    pub async fn run(&mut self, ctx: &Ctx, input: &RuntimeInput) -> Result<RoundResult> {
        let work = match input.kind {
            Kind::Assess => return self.assess(ctx, input).await.map(RoundResult::Review),
            Kind::Check => return self.recheck(ctx, input).await.map(RoundResult::Check),
            Kind::Perform => input.work.as_ref().ok_or_else(|| failure(RuntimeError::InvalidInput))?,
        };
        let mut workspace = None;
        // The plan and evaluation phases of a change run each work in their own fresh workspace.
        let result = match change_phase(work) {
            Some(RuntimeWorkInputPhase::Plan) => Box::pin(self.plan(ctx, work)).await?,
            Some(RuntimeWorkInputPhase::Evaluate) => Box::pin(self.evaluate(ctx, work)).await?,
            _ => Box::pin(self.perform(ctx, work, &mut workspace)).await?,
        };
        self.close(ctx, result, workspace.as_mut()).await.map(RoundResult::Work)
    }

    /// Passes the current step on. A report never changes the work, so one that panics is only lost.
    pub fn report(&self, phase: RuntimeObservationPhase) {
        if let Some(report) = self.phase {
            let _ = catch_unwind(AssertUnwindSafe(|| report(phase)));
        }
    }

    /// The runner's clock, in milliseconds.
    pub fn now(&self) -> f64 {
        (self.now)()
    }

    /// Whether the round was cancelled or reached its deadline.
    pub fn is_over(&self, ctx: &Ctx) -> bool {
        ctx.is_ended() || self.now() >= self.deadline
    }

    /// What is left of the round, in whole milliseconds: cancelled once its context ended, `budget_exhausted` once
    /// nothing is.
    pub fn remaining(&self, ctx: &Ctx) -> Result<Duration> {
        if ctx.is_ended() {
            return Err(failure(RuntimeError::Cancelled));
        }
        let remaining = (self.deadline - self.now()).floor();
        if remaining <= 0.0 {
            return Err(failure(RuntimeError::BudgetExhausted));
        }
        Ok(milliseconds(remaining))
    }

    /// The round's deadline on the clock waits are measured with.
    pub fn deadline(&self) -> Instant {
        Instant::now() + milliseconds(self.deadline - self.now())
    }

    /// Codex's version, which every result names.
    pub fn tool_version(&self) -> String {
        self.options.readiness.codex.clone().unwrap_or_default()
    }

    /// A work result with nothing but the candidate and the usage.
    pub fn result(&self, candidate: Candidate, usage: Option<RuntimeWorkResultUsage>) -> RuntimeWorkResult {
        RuntimeWorkResult {
            model: self.options.model.clone(),
            tool_version: self.tool_version(),
            usage,
            ..RuntimeWorkResult::new(candidate)
        }
    }

    /// The checks the factory verification passed, the only ones an import is told were confirmed; None when nothing was
    /// verified.
    pub fn verified_checks(&self) -> Option<Vec<DevelopmentCheck>> {
        let factory = self.factory.as_ref()?;
        let passed = factory.checks.iter().filter(|check| check.status == CheckStatus::Passed);
        let registered = passed.map(|check| DevelopmentCheck {
            name: check.name.clone(),
            command: check.command.clone(),
            ..DevelopmentCheck::default()
        });
        Some(registered.collect())
    }
}
