//! The workspace hooks and the installation of the declared language tools of a round, and how a round closes. A step
//! that fails or times out before Codex ends the round without it; every later one is recorded only.

use std::path::Path;

use base::Result;
use cruntime::{
    FactoryHooks, HookResult, HookResultHook as Hook, HookResultStatus as Status, Kind, Record, RuntimeInput,
    RuntimeWorkInputPhase, RuntimeWorkResult, RuntimeWorkResultWorkspaceState as WorkspaceState,
};
use ctx::Ctx;
use domain::Stage;
use rt_sandbox::hooks::{Process, run_hook, timeout};
use rt_sandbox::languagetools::{Installation, declared, install};
use rt_workspace::{Workspace, close_round};

use crate::failure::{is_fatal, is_stopping};
use crate::round::{Round, change_phase};

/// What a round declares to run around its model work, and what ran.
#[derive(Default)]
pub(crate) struct Steps {
    /// The workspace hooks; None for a round that runs none.
    pub hooks: Option<FactoryHooks>,
    /// The language tools the round installs before anything of the profile runs.
    pub tools: Option<Record<String>>,
    pub results: Vec<HookResult>,
}

impl Steps {
    /// Workspace hooks belong to modifying rounds, a change run's builds; every other task, the plan and evaluation
    /// phases included, keeps its fixed shape. The declared language tools serve a build, the probes of an evaluation
    /// and a head's re-check; a plan runs nothing it would need them for. A UI test side prepares its own workspaces
    /// outside the round's hooks.
    pub fn of(input: &RuntimeInput) -> Steps {
        let work = match input.kind {
            Kind::Check => return Steps { tools: input.tools.clone(), ..Steps::default() },
            Kind::Assess => None,
            Kind::Perform => input.work.as_ref(),
        };
        let factory = work.and_then(|work| work.run.profile.factory.clone()).unwrap_or_default();
        match work.and_then(change_phase) {
            Some(RuntimeWorkInputPhase::Build) => {
                Steps { hooks: factory.hooks, tools: factory.tools, ..Steps::default() }
            }
            Some(RuntimeWorkInputPhase::Evaluate) => Steps { tools: factory.tools, ..Steps::default() },
            Some(RuntimeWorkInputPhase::Plan) | None => Steps::default(),
        }
    }

    /// The declared script, if any.
    fn script(&self, hook: fn(&FactoryHooks) -> &Option<String>) -> Option<String> {
        script(hook(self.hooks.as_ref()?)).map(str::to_owned)
    }

    /// Records a hook the round owed and could not run: its time ended or it was cancelled.
    fn not_run(&mut self, hook: Hook) {
        self.results.push(HookResult { not_run: Some(true), ..HookResult::new(hook, Status::TimedOut) });
    }

    fn passed(&self, hook: Hook) -> bool {
        self.results.iter().any(|result| result.hook == hook && result.status == Status::Passed)
    }
}

/// The script of a hook; an empty one declares none.
pub(crate) fn script(declared: &Option<String>) -> Option<&str> {
    declared.as_deref().filter(|script| !script.is_empty())
}

impl Round<'_> {
    /// Runs one hook in the workspace and records it. A failure to run it at all is recorded as failed; only a
    /// cancellation, the deadline or an unconfirmed end stops the round.
    pub async fn hook(&mut self, ctx: &Ctx, workspace: &Path, hook: Hook, script: String) -> Result<HookResult> {
        let limits = self.steps.hooks.clone().unwrap_or_default();
        let process = Process {
            root: self.root.into(),
            workspace: workspace.into(),
            script,
            timeout: timeout(&limits, self.remaining(ctx)?),
            network: self.options.network.clone(),
            tools: self.tools.clone(),
            dependency_cache: true,
            ..Process::default()
        };
        let result = match run_hook(ctx, &*self.options.isolation, hook, process).await {
            Err(error) if is_stopping(&error) => return Err(error),
            ran => ran.unwrap_or_else(|_| HookResult::new(hook, Status::Failed)),
        };
        self.steps.results.push(result.clone());
        Ok(result)
    }

    /// Installs the declared language tools, before any hook and model process of the round, within the hooks' time limit
    /// of `limits`, and records the step with the hooks. Afterwards every process of the round runs with them. A failed
    /// or timed-out installation is answered, and the caller then ends without Codex, as after a failed `afterCreate`;
    /// without declared tools nothing is installed and PATH stays fixed.
    pub async fn install_tools(&mut self, ctx: &Ctx, limits: &FactoryHooks) -> Result<Option<HookResult>> {
        let Some(tools) = self.steps.tools.as_ref().filter(|tools| !tools.is_empty()) else { return Ok(None) };
        let installation = Installation {
            root: self.root.into(),
            tools: declared(tools),
            timeout: timeout(limits, self.remaining(ctx)?),
            network: self.options.network.clone(),
        };
        let (result, tools) = match install(ctx, &*self.options.isolation, installation).await {
            Ok(installed) => (installed.result, installed.tools),
            Err(error) if is_stopping(&error) => return Err(error),
            Err(_) => (HookResult::new(Hook::InstallTools, Status::Failed), None),
        };
        self.steps.results.push(result.clone());
        self.remaining(ctx)?;
        self.tools = tools;
        Ok(self.tools.is_none().then_some(result))
    }

    /// Runs `afterCreate` and then `beforeRun`, right after the round's workspace is prepared and before Codex. The tree
    /// they leave becomes the baseline, so files only they changed never enter the candidate. The first failure or
    /// timeout is answered; the round then ends without Codex.
    pub async fn prepare_workspace(&mut self, ctx: &Ctx, workspace: &mut Workspace) -> Result<Option<HookResult>> {
        let after_create = self.steps.script(|hooks| &hooks.after_create);
        let before_run = self.steps.script(|hooks| &hooks.before_run);
        if after_create.is_none() && before_run.is_none() {
            return Ok(None);
        }
        // A reused workspace was already prepared when it was made; only `beforeRun` runs every round.
        let reused = self.cache.as_ref().is_some_and(|cache| cache.state == WorkspaceState::Reused);
        let scripts = [(Hook::AfterCreate, after_create.filter(|_| !reused)), (Hook::BeforeRun, before_run)];
        let prepared = workspace.tree()?;
        let failed = self.run_in_turn(ctx, &workspace.path, scripts).await;
        workspace.rebase(prepared)?;
        failed
    }

    /// Runs the hooks until one does not pass, which is answered.
    async fn run_in_turn(
        &mut self,
        ctx: &Ctx,
        workspace: &Path,
        scripts: [(Hook, Option<String>); 2],
    ) -> Result<Option<HookResult>> {
        for (hook, script) in scripts {
            let Some(script) = script else { continue };
            let result = self.hook(ctx, workspace, hook, script).await?;
            self.remaining(ctx)?;
            if result.status != Status::Passed {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    /// Runs `beforeRemove` on a cached workspace about to be replaced; recorded only, it never stops the round.
    pub async fn before_replacement(&mut self, ctx: &Ctx, workspace: &Path) -> Result<()> {
        let Some(script) = self.steps.script(|hooks| &hooks.before_remove) else { return Ok(()) };
        match self.hook(ctx, workspace, Hook::BeforeRemove, script).await {
            Err(error) if is_fatal(&error) => Err(error),
            _ => Ok(()),
        }
    }

    /// Runs `afterRun` once Codex ended and the candidate was read, recorded only; it runs whatever the round left in the
    /// workspace, and what it changes stays out of the candidate.
    pub async fn after_run(&mut self, ctx: &Ctx, workspace: &Workspace) -> Result<()> {
        if !std::mem::take(&mut self.after_run_due) {
            return Ok(());
        }
        let Some(script) = self.steps.script(|hooks| &hooks.after_run) else { return Ok(()) };
        if self.is_over(ctx) {
            self.steps.not_run(Hook::AfterRun);
            return Ok(());
        }
        self.hook(ctx, &workspace.path, Hook::AfterRun, script).await.map(drop)
    }

    /// Runs the round's remaining hooks before cleanup and adds what the result carries about them. The end of a round
    /// in the request's cached workspace is recorded for reuse, except for a round that crossed an isolation boundary.
    /// `workspace` is the one a modifying round opened.
    pub async fn close(
        &mut self,
        ctx: &Ctx,
        mut result: RuntimeWorkResult,
        workspace: Option<&mut Workspace>,
    ) -> Result<RuntimeWorkResult> {
        if result.rate_limits.get().is_none()
            && let Some(limits) = self.rate_limits.take()
        {
            result.rate_limits = limits.into();
        }
        if let Some(factory) = self.factory.take() {
            result.factory_verification = Some(factory);
        }
        if let Some(workspace) = workspace
            && self.steps.hooks.is_some()
        {
            // These hooks never change the round's result; only an unconfirmed end of one is not recoverable.
            match self.run_remaining_hooks(ctx, workspace).await {
                Err(error) if is_fatal(&error) => return Err(error),
                _ => {}
            }
        }
        // Every round that used the cache says so, whether or not the profile has workspace hooks.
        if let Some(cache) = self.cache.take() {
            // A round that crossed an isolation boundary may have left anything anywhere in the workspace, ignored paths
            // included: its end is never recorded, so the next round makes the workspace again.
            let violated = result.isolation_violated == Some(true);
            if cache.state != WorkspaceState::Off
                && let Some(root) = &self.options.workspace_cache
                && result.candidate.kind == Stage::Change
                && !violated
            {
                // A made workspace is prepared once `afterCreate` passed in it, or when the profile has none.
                let declared = self.steps.script(|hooks| &hooks.after_create).is_some();
                let prepared = !declared || self.steps.passed(Hook::AfterCreate);
                let changes = result.candidate.changes.as_deref().unwrap_or_default();
                // Without the record the next round makes the workspace again.
                let _ = close_round(root, changes, prepared);
            }
            result.workspace = Some(cache);
        }
        if !self.steps.results.is_empty() {
            result.hooks = Some(std::mem::take(&mut self.steps.results));
        }
        Ok(result)
    }

    /// Runs `afterRun` when it is still due, and `beforeRemove` in a workspace that goes with the round. A cached one
    /// stays for the request's next round; it is removed, after its hook, when it is replaced.
    async fn run_remaining_hooks(&mut self, ctx: &Ctx, workspace: &Workspace) -> Result<()> {
        self.after_run(ctx, workspace).await?;
        let kept = self.cache.as_ref().is_some_and(|cache| cache.state != WorkspaceState::Off);
        let Some(script) = self.steps.script(|hooks| &hooks.before_remove).filter(|_| !kept) else {
            return Ok(());
        };
        if self.is_over(ctx) {
            self.steps.not_run(Hook::BeforeRemove);
            return Ok(());
        }
        self.hook(ctx, &workspace.path, Hook::BeforeRemove, script).await.map(drop)
    }
}
