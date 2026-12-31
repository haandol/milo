//! Runs the registered checks: each in a network namespace of its own with only a working loopback, without
//! credentials, within its own time limit and what remains of the round.

use std::path::Path;
use std::time::Duration;

use base::Result;
use cruntime::{Check, ProbeReceiptBaseStatus as Status, RuntimeError, RuntimeObservationPhase};
use ctx::Ctx;
use domain::{CHECK_TIMEOUT_MS, CheckIdentity, CheckResult, check_identity};
use rt_process::{ExitResult, factory_verification};
use rt_prompts::{CONTINUATION_OUTPUT_CHARS, continuation_prompt};
use rt_sandbox::sandbox::CommandOptions;

use crate::failure::failure;
use crate::round::Round;

/// The time limit of a registered check that declares none: the baseline verification's time for each check, so a check
/// registered there finishes within the same time in a round.
pub const DEFAULT_CHECK_TIMEOUT: Duration = factory_verification::CHECK_TIMEOUT;

/// What checks established, and what they printed.
#[derive(Debug, Default)]
pub(crate) struct CheckRun {
    pub results: Vec<CheckResult>,
    /// For each result the bounded tail of what the check printed, empty for a passed one: only for the next turn of the
    /// same thread, as raw check output never leaves the runner in a result.
    pub outputs: Vec<String>,
}

impl CheckRun {
    /// The prompt of the turn that repairs what the checks found.
    pub fn continuation(&self, turn: i64) -> Result<String> {
        continuation_prompt(turn.try_into()?, &self.results, &self.outputs)
    }
}

impl Round<'_> {
    /// Runs registered checks in the workspace. A check that reaches its own limit is stopped with every process it
    /// started and failed with a summary that names the limit; the next check still runs. A check that could not start, or
    /// ended without a confirmed result (the round's deadline or cancellation included), is unknown.
    pub async fn run_checks(&self, ctx: &Ctx, workspace: &Path, registered: &[Check]) -> Result<CheckRun> {
        if !registered.is_empty() {
            self.report(RuntimeObservationPhase::Checking);
        }
        let mut run = CheckRun::default();
        for check in registered {
            let (result, output) = if self.is_over(ctx) {
                let summary = "Check did not start before cancellation or deadline.";
                (CheckResult { summary: summary.into(), ..unknown(check) }, String::new())
            } else {
                self.run_check(ctx, workspace, check).await?
            };
            run.results.push(result);
            run.outputs.push(output);
        }
        Ok(run)
    }

    async fn run_check(&self, ctx: &Ctx, workspace: &Path, check: &Check) -> Result<(CheckResult, String)> {
        let started = self.now();
        let remaining = self.remaining(ctx)?;
        let limit = limit_of(self.registered, check, DEFAULT_CHECK_TIMEOUT);
        let ended = self.run_isolated(ctx, workspace, check, limit.min(remaining)).await?;
        let mut result = CheckResult { duration_ms: (self.now() - started).ceil(), ..unknown(check) };
        let code = ended.code.filter(|_| !ended.aborted && !ended.timed_out && !ended.overflow);
        if let Some(code) = code {
            result.exit_code = Some(code.into());
            result.status = if code == 0 { Status::Passed } else { Status::Failed };
            result.summary = format!("Registered check exited with code {code}.");
        } else if ended.timed_out && !ended.aborted && limit <= remaining {
            // The check's own limit stopped it, not the round's end: a result the runner established.
            result.status = Status::Failed;
            result.summary =
                format!("Registered check reached its time limit of {} and was stopped.", duration_text(limit));
        } else {
            result.summary = "Check ended without a confirmed result.".into();
        }
        let output = if result.status == Status::Passed { String::new() } else { output_tail(&ended) };
        Ok((result, output))
    }

    /// Runs a check's command with the isolation of registered checks and answers how it ended, once that is confirmed.
    pub async fn run_isolated(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        check: &Check,
        timeout: Duration,
    ) -> Result<ExitResult> {
        let options = CommandOptions {
            timeout,
            loopback: true,
            dependency_cache: true,
            tools: self.tools.clone(),
            ..CommandOptions::default()
        };
        let ended = self.options.isolation.command(ctx, workspace, &check.command, options).await?;
        if ended.terminated { Ok(ended) } else { Err(failure(RuntimeError::OutcomeUnknown)) }
    }
}

/// A check's own time limit: what it declares, else what the registered check of the same name and command declares, else
/// `fallback`. A declared value outside [`CHECK_TIMEOUT_MS`], which the contract never carries, is taken at the nearest
/// bound.
pub(crate) fn limit_of(registered: &[Check], check: &Check, fallback: Duration) -> Duration {
    let same = |registered: &&Check| identity_of(registered) == identity_of(check);
    let registered = || registered.iter().rev().filter(same).find_map(|registered| registered.timeout_ms);
    let Some(declared) = check.timeout_ms.or_else(registered) else { return fallback };
    let limit = declared.clamp(CHECK_TIMEOUT_MS.min, CHECK_TIMEOUT_MS.max);
    Duration::from_millis(limit.unsigned_abs())
}

fn identity_of(check: &Check) -> CheckIdentity<'_> {
    check_identity(&check.name, &check.command)
}

/// The result of a check nothing is known of.
fn unknown(check: &Check) -> CheckResult {
    CheckResult { command: check.command.clone(), name: check.name.clone(), ..CheckResult::new(Status::Unknown) }
}

/// A time limit as a summary names it: whole minutes, else whole seconds, else milliseconds.
pub(crate) fn duration_text(limit: Duration) -> String {
    let milliseconds = limit.as_millis();
    let (count, unit) = match milliseconds {
        _ if milliseconds % 60_000 == 0 => (milliseconds / 60_000, "minute"),
        _ if milliseconds % 1000 == 0 => (milliseconds / 1000, "second"),
        _ => (milliseconds, "millisecond"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

/// The end of what a check printed, its standard output followed by its standard error.
fn output_tail(ended: &ExitResult) -> String {
    let kept = |text| tail(text, CONTINUATION_OUTPUT_CHARS);
    kept(&format!("{}{}", kept(&ended.stdout), kept(&ended.stderr))).to_owned()
}

/// The end of the text, at most `length` UTF-16 code units and never a part of a character.
pub(crate) fn tail(text: &str, length: usize) -> &str {
    let mut kept = 0;
    let fits = |(_, character): &(usize, char)| {
        kept += character.len_utf16();
        kept <= length
    };
    let start = text.char_indices().rev().take_while(fits).last().map_or(text.len(), |(at, _)| at);
    &text[start..]
}
