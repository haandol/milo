//! The gate's rounds of work, each with what must hold of its result.

use std::path::Path;
use std::time::Duration;

use base::Result;
use cruntime::{
    BusinessAssessment, Candidate, CandidateCheck, EvaluationVerdictNext, Kind, PlanOutput, ProbeReceipt,
    ProbeReceiptBaseStatus, RuntimeInput, RuntimeWorkInput, RuntimeWorkResult,
};
use ctx::Ctx;
use domain::{Stage, validate_workflow_execution};
use jsjson::Object;
use rt_runner::{Hooks, RoundResult, Runner};
use tokio::time::Instant;

use crate::expectation::{Unmet, ensure, expected};
use crate::fixture;
use crate::provider::{Job, Provider};

/// How long the cancelled round's command has to start.
const COMMAND_START: Duration = Duration::from_secs(15);

/// How often the gate looks whether it did.
const COMMAND_START_STEP: Duration = Duration::from_millis(50);

/// How long a cancelled round may take to end.
const CANCELLATION: Duration = Duration::from_secs(30);

/// What the rounds run on.
pub struct Rounds<'a> {
    pub ctx: &'a Ctx,
    pub runner: Runner,
    pub provider: &'a Provider,
}

impl Rounds<'_> {
    /// Runs the round of the input, which must keep the contract.
    pub async fn perform(&self, ctx: &Ctx, input: &Object) -> Result<RuntimeWorkResult> {
        let work: RuntimeWorkInput = cruntime::decode_as("runtimeWorkInput", input.to_json().as_bytes())?;
        let input = RuntimeInput { work: Some(work), ..RuntimeInput::new(Kind::Perform) };
        match self.runner.run(ctx, &input, Hooks::default()).await? {
            RoundResult::Work(result) => Ok(result),
            _ => Err(Unmet("The round must return a work result.".to_owned()).into()),
        }
    }

    /// A round that changes one file, which its registered check verifies, on the pinned app-server: one thread, one turn,
    /// its totals counted once.
    pub async fn modify(&self, change: &Object) -> Result<Candidate> {
        let result = self.perform(self.ctx, change).await?;
        ensure(result.interrupted.is_none(), "The change must not be interrupted.")?;
        let candidate = result.candidate;
        ensure(candidate.kind == Stage::Change, "Unexpected candidate kind.")?;
        let changes = candidate.changes.as_deref().unwrap_or_default();
        ensure(
            changes.iter().any(|change| change.path == "answer.txt" && change.content.as_deref() == Some("after")),
            "The change must store after.",
        )?;
        let checks = candidate.checks.as_deref().unwrap_or_default();
        ensure(
            matches!(checks, [CandidateCheck { status: ProbeReceiptBaseStatus::Passed, .. }]),
            "The registered check must pass.",
        )?;
        let turns = result.usage.and_then(|usage| usage.turns);
        let told = turns.map_or("none".to_owned(), |turns| turns.to_string());
        ensure(turns == Some(1), format!("The modifying round must run as one app-server turn (turns: {told})."))?;
        Ok(candidate)
    }

    /// A round that hands its change from the writing step of a workflow to the checking one.
    pub async fn run_staged_workflow(&self, change: &Object) -> Result<()> {
        let staged = fixture::staged_workflow(change)?;
        let result = self.perform(self.ctx, &staged).await?;
        ensure(result.interrupted.is_none(), "The workflow must not be interrupted.")?;
        ensure(result.candidate.kind == Stage::Change, "Unexpected candidate kind.")?;
        let observed = result.workflow_observations.unwrap_or_default();
        let steps: Vec<&str> = observed.iter().map(|step| step.step_id.as_str()).collect();
        ensure(
            steps == ["native-write", "native-check"],
            "The workflow must run the writer and then the checker.",
        )?;
        validate_workflow_execution(&fixture::workflow_profile(&staged)?, Stage::Change, &observed)
    }

    /// The build of a change that an accepted decision scopes. A build never evaluates: no planner, probe writer or judge
    /// runs.
    pub async fn build(&self, business: &Object) -> Result<Candidate> {
        let result = self.perform(self.ctx, business).await?;
        ensure(result.interrupted.is_none(), "The build must not be interrupted.")?;
        ensure(result.candidate.kind == Stage::Change, "Unexpected candidate kind.")?;
        ensure(result.business_assessment.is_none(), "A build must not evaluate.")?;
        for job in [Job::Plan, Job::Probes, Job::Judge] {
            ensure(self.provider.asked(job) == 0, format!("A build must not run {}.", job.name()))?;
        }
        Ok(result.candidate)
    }

    /// The read-only plan phase.
    pub async fn plan(&self, business: &Object) -> Result<PlanOutput> {
        let result = self.perform(self.ctx, &fixture::planning(business)).await?;
        ensure(result.interrupted.is_none(), "The plan must not be interrupted.")?;
        ensure(result.isolation_violated.is_none(), "The plan must keep its isolation.")?;
        let plan = expected(result.plan, "The plan phase must return a plan.")?;
        let scenarios: Vec<&str> = plan.scenarios.iter().map(|scenario| scenario.scenario_id.as_str()).collect();
        ensure(scenarios == ["answer-after"], "The plan must name the request's scenario.")?;
        ensure(self.provider.asked(Job::Plan) == 1, "One planner must run.")?;
        Ok(plan)
    }

    /// The evaluation of the build by a probe written from the plan alone. The runner runs the probe after the writer
    /// ended: it fails at the base and passes on the candidate, so no judge is needed and the receipts carry no choice.
    pub async fn evaluate(&self, evaluation: &Object) -> Result<BusinessAssessment> {
        let result = self.perform(self.ctx, evaluation).await?;
        ensure(result.interrupted.is_none(), "The evaluation must not be interrupted.")?;
        let assessment =
            expected(result.business_assessment, "The evaluation must return its probes and receipts.")?;
        ensure(assessment.plan_revision == 1, "The assessment must name the plan revision.")?;
        ensure(assessment.probes.len() == 1, "The evaluation must write one probe.")?;
        ensure(
            receipt_statuses(&assessment.receipts) == ["failed/passed"],
            "The probe must fail at the base and pass on the candidate.",
        )?;
        ensure(assessment.verdict.is_none(), "Proving receipts need no verdict.")?;
        ensure(self.provider.asked(Job::Probes) == 2, "The probe writer must run its command and answer.")?;
        ensure(self.provider.asked(Job::Judge) == 0, "Proving receipts need no judge.")?;
        Ok(assessment)
    }

    /// A later evaluation by the same plan revision gets the probes fixed. A candidate without the change fails its probe
    /// on both sides, so a read-only judge chooses what follows.
    pub async fn evaluate_again(&self, evaluation: &Object, assessed: &BusinessAssessment) -> Result<()> {
        let repeated = fixture::repeated_evaluation(evaluation, assessed)?;
        let result = self.perform(self.ctx, &repeated).await?;
        ensure(result.interrupted.is_none(), "The repeated evaluation must not be interrupted.")?;
        let assessment = expected(
            result.business_assessment.filter(|again| receipt_statuses(&again.receipts) == ["failed/failed"]),
            "The fixed probe must fail on both sides without the change.",
        )?;
        ensure(
            assessment.verdict.is_some_and(|verdict| verdict.next == EvaluationVerdictNext::Rebuild),
            "The judge must choose a rebuild.",
        )?;
        ensure(self.provider.asked(Job::Probes) == 2, "Fixed probes need no probe writer.")?;
        ensure(self.provider.asked(Job::Judge) == 1, "One judge must run.")
    }

    /// The read-only session review of the completed change.
    pub async fn review(&self, change: &Object, completed: &Candidate) -> Result<()> {
        let result = self.perform(self.ctx, &fixture::review(change, completed)?).await?;
        ensure(result.candidate.kind == Stage::Review, "The review must return a review candidate.")?;
        ensure(result.interrupted.is_none(), "The review must not be interrupted.")?;
        ensure(self.provider.asked(Job::Review) >= 2, "The review must run its command and answer.")
    }

    /// The preparation of an ontology, whose candidate the image's own validator checks in the isolation: a sound candidate
    /// completes the round, and one that contradicts its model only interrupts it.
    pub async fn prepare_ontology(&self, change: &Object) -> Result<()> {
        for (title, is_sound) in [("native-ontology", true), ("native-unsound-ontology", false)] {
            let result = self.perform(self.ctx, &fixture::ontology(change, title)).await?;
            ensure(result.candidate.kind == Stage::Ontology, "The ontology round must return its candidate.")?;
            let is_complete = result.interrupted.is_none();
            ensure(!is_sound || is_complete, "The image's validator must accept a sound ontology.")?;
            ensure(
                is_sound || !is_complete,
                "The image's validator must refuse an ontology that contradicts itself.",
            )?;
        }
        Ok(())
    }

    /// Cancels a round while its command, which ignores the termination signal, runs below `tasks`. Answers how long the
    /// round took to end.
    pub async fn cancel(&self, change: &Object, tasks: &Path) -> Result<Duration> {
        let input = fixture::titled(change, "native-cancel");
        let (cancelling, cancel) = self.ctx.with_cancel();
        let cancelled = async {
            let has_started = self.cancelled_command_starts(tasks).await;
            cancel.cancel();
            (has_started, Instant::now())
        };
        let (result, (has_started, cancelled)) = tokio::join!(self.perform(&cancelling, &input), cancelled);
        let took = cancelled.elapsed();
        let result = result?;
        ensure(has_started?, "Native cancellation command must actually start.")?;
        ensure(result.interrupted == Some(true), "The cancelled round must be interrupted.")?;
        ensure(took <= CANCELLATION, "Cancellation must end within the termination window.")?;
        Ok(took)
    }

    /// Whether the command of a round below `tasks` starts in time: it writes a file to its workspace first.
    async fn cancelled_command_starts(&self, tasks: &Path) -> Result<bool> {
        let deadline = Instant::now() + COMMAND_START;
        while Instant::now() < deadline {
            for task in std::fs::read_dir(tasks)? {
                let task = task?;
                let is_round = task.file_name().as_encoded_bytes().starts_with(b"milo-work-");
                // A round that has not reached its command yet has no file.
                let started = std::fs::read(task.path().join("workspace").join("cancel-started"));
                if is_round && started.is_ok_and(|started| started == b"yes") {
                    return Ok(true);
                }
            }
            self.ctx.sleep(COMMAND_START_STEP).await?;
        }
        Ok(false)
    }
}

/// Each receipt's status at the base and on the candidate, as `base/candidate`.
pub fn receipt_statuses(receipts: &[ProbeReceipt]) -> Vec<String> {
    receipts.iter().map(|receipt| format!("{}/{}", receipt.base.status, receipt.candidate.status)).collect()
}
