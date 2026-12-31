//! The plan phase of a change run.

use base::Result;
use cruntime::{
    RuntimeObservationPhase, RuntimeWorkInput, RuntimeWorkResult, RuntimeWorkResultStalledProcess as Stalled,
    RuntimeWorkResultUsage,
};
use ctx::Ctx;
use rt_prompts::plan_prompt;
use rt_workspace::{Tree, Workspace, prepare};

use crate::failure::is_fatal;
use crate::round::Round;
use crate::{answers, candidates, effort};

const SUMMARY: &str = "Planned the interface and test method of every required scenario.";

/// Whether the workspace still holds exactly the tree; one that can no longer be read does not.
pub(crate) fn holds(workspace: &Workspace, tree: &Tree) -> bool {
    workspace.tree().is_ok_and(|now| now == *tree)
}

/// The result of a phase whose process crossed its isolation.
pub(crate) fn violated(result: RuntimeWorkResult) -> RuntimeWorkResult {
    RuntimeWorkResult { interrupted: Some(true), isolation_violated: Some(true), ..result }
}

/// The result of a phase whose process wrote nothing for the stall period.
pub(crate) fn stalled(process: Stalled, result: RuntimeWorkResult) -> RuntimeWorkResult {
    RuntimeWorkResult { stalled: Some(true), stalled_process: Some(process), ..result }
}

impl Round<'_> {
    /// Runs the planner once, read-only in a fresh copy of the start point, without workspace hooks or the request's
    /// cached workspace. It writes, for every required scenario, the interface the build provides and an offline test
    /// method; a workspace it changed crossed its read-only mount. Any failure but an unconfirmed end leaves an
    /// interrupted result with the usage known so far.
    pub async fn plan(&mut self, ctx: &Ctx, work: &RuntimeWorkInput) -> Result<RuntimeWorkResult> {
        let mut usage = None;
        match self.make_plan(ctx, work, &mut usage).await {
            Err(error) if !is_fatal(&error) => Ok(RuntimeWorkResult {
                interrupted: Some(true),
                ..self.result(candidates::unchanged(work, SUMMARY), usage)
            }),
            planned => planned,
        }
    }

    async fn make_plan(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        usage: &mut Option<RuntimeWorkResultUsage>,
    ) -> Result<RuntimeWorkResult> {
        self.report(RuntimeObservationPhase::Planning);
        let workspace = prepare(ctx, self.root, &work.snapshot, &candidates::start_changes(work)).await?;
        let before = workspace.tree()?;
        let (prompt, schema) = (plan_prompt(work)?, answers::schema("planOutput"));
        let answer = self.invoke(ctx, &workspace.path, effort::PLAN, prompt, &schema, true).await?;
        usage.clone_from(&answer.usage);
        let result = |usage| self.result(candidates::unchanged(work, SUMMARY), usage);
        if !holds(&workspace, &before) {
            return Ok(violated(result(answer.usage)));
        }
        // The control service plans again after a stall.
        if answer.is_stalled(ctx) {
            return Ok(stalled(Stalled::Planning, result(None)));
        }
        answer.require_completed()?;
        self.remaining(ctx)?;
        // An answer outside the plan schema is no plan: the control service rejects it and plans again.
        let plan = answers::read_plan(&answer.text).ok();
        Ok(RuntimeWorkResult { plan, ..result(answer.usage) })
    }
}
