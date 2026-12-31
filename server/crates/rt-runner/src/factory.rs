//! Verifies a factory definition for a baseline run, before its import.

use std::fs::{self, DirBuilder};
use std::mem;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use base::{Result, ResultExt};
use cruntime::{
    Check, FactoryHooks, FactoryVerificationInput, FactoryVerificationOutput, FactoryVerificationOutputCheck,
    FactoryVerificationOutputCheckStatus as CheckStatus, FactoryVerificationOutputCheckStep as Step, HookResult,
    HookResultHook as Hook, HookResultStatus, RuntimeError, RuntimeObservationPhase, RuntimeWorkInput,
};
use ctx::Ctx;
use rt_process::factory_verification::{check_exclusion, preparation_exclusion};
use rt_workspace::prepare;

use crate::checks::{DEFAULT_CHECK_TIMEOUT, limit_of};
use crate::failure::failure;
use crate::hooks::{Steps, script};
use crate::round::Round;
use crate::runner::OWNER;

impl Round<'_> {
    /// Verifies the definition in a workspace of its own made from the baseline commit. The declared language tools are
    /// installed and then `after_create` runs, each like a modifying round's preparation: no secrets, egress only
    /// through the filtering proxy to public addresses, the hooks' time limit. Each check then runs as a registered check
    /// does, with only a loopback of its own and no secrets, within its own time limit (the one it declares, else the
    /// default) and what remains of the run; one that reaches its limit is stopped and excluded as timed out, and the
    /// next one runs. A preparation step that fails or times out excludes every check with its reason, and none runs. Raw
    /// output never leaves the runner; only the reason it shows. The installed tools serve these checks only: the import
    /// afterwards runs with the fixed PATH. A cancellation, the run's deadline and an unconfirmed end stop the run.
    pub async fn verify_factory(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        verification: &FactoryVerificationInput,
    ) -> Result<FactoryVerificationOutput> {
        let directory = self.root.join("factory-verification");
        DirBuilder::new().mode(OWNER).create(&directory).context("make the verification directory")?;
        let hooks = FactoryHooks {
            after_create: script(&verification.after_create).map(str::to_owned),
            timeout_ms: verification.hook_timeout_ms.filter(|limit| *limit != 0),
            ..FactoryHooks::default()
        };
        let own = Steps { hooks: Some(hooks), tools: verification.tools.clone(), ..Steps::default() };
        let steps = mem::replace(&mut self.steps, own);
        self.report(RuntimeObservationPhase::Checking);
        let checks = self.verify_checks(ctx, work, &verification.checks, &directory).await;
        let own = mem::replace(&mut self.steps, steps);
        self.tools = None;
        let _ = fs::remove_dir_all(&directory);
        Ok(FactoryVerificationOutput {
            checks: checks?,
            digest: verification.digest.clone(),
            preparation: own.results,
        })
    }

    async fn verify_checks(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        checks: &[Check],
        directory: &Path,
    ) -> Result<Vec<FactoryVerificationOutputCheck>> {
        let workspace = prepare(ctx, directory, &work.snapshot, &[]).await?;
        if let Some(failed) = self.prepare_verification(ctx, &workspace.path).await? {
            return Ok(checks.iter().map(|check| excluded_by(&failed, check)).collect());
        }
        let mut verified = Vec::with_capacity(checks.len());
        for check in checks {
            verified.push(self.verify_check(ctx, &workspace.path, check).await?);
        }
        Ok(verified)
    }

    /// Installs the declared tools and runs `after_create`; answers the step that did not pass.
    async fn prepare_verification(&mut self, ctx: &Ctx, workspace: &Path) -> Result<Option<HookResult>> {
        let hooks = self.steps.hooks.clone().unwrap_or_default();
        if let Some(failed) = self.install_tools(ctx, &hooks).await? {
            return Ok(Some(failed));
        }
        let Some(script) = hooks.after_create else { return Ok(None) };
        let result = self.hook(ctx, workspace, Hook::AfterCreate, script).await?;
        self.remaining(ctx)?;
        Ok(Some(result).filter(|result| result.status != HookResultStatus::Passed))
    }

    async fn verify_check(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        check: &Check,
    ) -> Result<FactoryVerificationOutputCheck> {
        let started = self.now();
        let remaining = self.remaining(ctx)?;
        // A check that hangs ends at its own limit, so the next check still runs and the import still follows.
        let undeclared = self.options.verification_check_timeout.unwrap_or(DEFAULT_CHECK_TIMEOUT);
        let limit = limit_of(self.registered, check, undeclared);
        let ended = self.run_isolated(ctx, workspace, check, limit.min(remaining)).await?;
        if ended.aborted {
            return Err(failure(RuntimeError::Cancelled));
        }
        let passed = !ended.timed_out && !ended.overflow && ended.code == Some(0);
        let status = if passed { CheckStatus::Passed } else { CheckStatus::Excluded };
        Ok(FactoryVerificationOutputCheck {
            command: check.command.clone(),
            duration_ms: (self.now() - started).ceil() as i64,
            exit_code: ended.code.filter(|_| !ended.timed_out).map(i64::from),
            name: check.name.clone(),
            reason: (!passed).then(|| check_exclusion(&ended)),
            ..FactoryVerificationOutputCheck::new(status, Step::Check)
        })
    }
}

/// The check after a preparation step that did not pass, which ran none.
fn excluded_by(failed: &HookResult, check: &Check) -> FactoryVerificationOutputCheck {
    let step = if failed.hook == Hook::InstallTools { Step::InstallTools } else { Step::AfterCreate };
    FactoryVerificationOutputCheck {
        command: check.command.clone(),
        name: check.name.clone(),
        reason: Some(preparation_exclusion(failed)),
        ..FactoryVerificationOutputCheck::new(CheckStatus::Excluded, step)
    }
}
