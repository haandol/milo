//! What a round does for a pull request: its isolated review, and the re-check of a head.

use base::Result;
use cruntime::{
    FactoryHooks, ProbeReceiptBaseStatus, RuntimeCheckResult, RuntimeCheckResultCheck, RuntimeError, RuntimeInput,
    RuntimeReviewResult, RuntimeReviewResultUsage, RuntimeSnapshot, RuntimeWorkResultUsage,
};
use ctx::Ctx;
use domain::{CheckResult, DevelopmentCheck};
use rt_prompts::review_prompt;
use rt_workspace::{Workspace, prepare};

use crate::failure::failure;
use crate::round::Round;
use crate::{answers, effort};

impl Round<'_> {
    /// Reviews the pull request: one read-only invocation in the fixed head that must change nothing.
    pub async fn assess(&mut self, ctx: &Ctx, input: &RuntimeInput) -> Result<RuntimeReviewResult> {
        let workspace = self.fixed_head(ctx, input).await?;
        let prompt = review_prompt(input)?;
        let schema = answers::schema("pullReview");
        let answer = self.invoke(ctx, &workspace.path, effort::ASSESS, prompt, &schema, true).await?;
        answer.require_completed()?;
        self.remaining(ctx)?;
        if !workspace.changes()?.is_empty() {
            return Err(failure(RuntimeError::InvalidInput));
        }
        Ok(RuntimeReviewResult {
            model: self.options.model.clone(),
            review: answers::read_pull_review(&answer.text)?,
            tool_version: self.tool_version(),
            usage: answer.usage.map(review_usage),
        })
    }

    /// Runs a head's registered checks on the fixed head itself. The declared language tools come first, as before a
    /// modifying round's checks; without them no check runs, and every one fails: a check that could not run never counts
    /// as passed. A check that changes the tree invalidates every result.
    pub async fn recheck(&mut self, ctx: &Ctx, input: &RuntimeInput) -> Result<RuntimeCheckResult> {
        let workspace = self.fixed_head(ctx, input).await?;
        let registered = input.checks.as_deref().unwrap_or_default();
        let limits = FactoryHooks { timeout_ms: input.tools_timeout_ms, ..FactoryHooks::default() };
        let failed = self.install_tools(ctx, &limits).await?;
        let hooks = Some(self.steps.results.clone()).filter(|steps| !steps.is_empty());
        if failed.is_some() {
            return Ok(RuntimeCheckResult { checks: registered.iter().map(without_tools).collect(), hooks });
        }
        let before = workspace.tree()?;
        let run = self.run_checks(ctx, &workspace.path, registered).await?;
        if !workspace.keeps(&before)? {
            return Err(failure(RuntimeError::InvalidInput));
        }
        Ok(RuntimeCheckResult { checks: run.results.into_iter().map(head_check).collect(), hooks })
    }

    async fn fixed_head(&self, ctx: &Ctx, input: &RuntimeInput) -> Result<Workspace> {
        let nothing = RuntimeSnapshot::default();
        prepare(ctx, self.root, input.snapshot.as_ref().unwrap_or(&nothing), &[]).await
    }
}

/// The result of a check whose language tools could not be installed.
fn without_tools(check: &DevelopmentCheck) -> RuntimeCheckResultCheck {
    RuntimeCheckResultCheck {
        command: check.command.clone(),
        name: check.name.clone(),
        summary: "The declared language tools could not be installed; the check did not run.".into(),
        ..RuntimeCheckResultCheck::new(ProbeReceiptBaseStatus::Failed)
    }
}

fn head_check(result: CheckResult) -> RuntimeCheckResultCheck {
    RuntimeCheckResultCheck {
        command: result.command,
        duration_ms: result.duration_ms,
        exit_code: result.exit_code,
        name: result.name,
        status: result.status,
        summary: result.summary,
    }
}

fn review_usage(usage: RuntimeWorkResultUsage) -> RuntimeReviewResultUsage {
    RuntimeReviewResultUsage {
        cached_input_tokens: usage.cached_input_tokens,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.total_tokens,
        turns: usage.turns,
    }
}
