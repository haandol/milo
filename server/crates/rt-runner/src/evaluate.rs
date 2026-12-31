//! The evaluation phase of a change run.
//!
//! The evaluator never sees the repository, the candidate or its paths: its workspace holds only the adopted plan with
//! the approved wording. The first evaluation of a plan revision writes the probes there; later ones receive them fixed
//! and write nothing. Only after the writer ended does the runner run each probe in fresh copies of the fixed base and of
//! the candidate. When the receipts prove every scenario no model judges them; otherwise a read-only judge sees the plan
//! and the receipts alone and chooses what follows, a claim the control service weighs against the receipts. No
//! workspace hook runs and the request's cached workspace is neither used nor changed.

use std::fs::DirBuilder;
use std::ops::ControlFlow::{self, Break, Continue};
use std::os::unix::fs::DirBuilderExt;

use base::{Result, ResultExt};
use cruntime::{
    BusinessAssessment, Change, EvaluationPlan, EvaluationProbe, EvaluationVerdict, EvaluationVerdictNext,
    ProbeReceipt, ProbeReceiptBase, ProbeReceiptBaseStatus, ProbeReceiptCandidate, RuntimeError,
    RuntimeObservationPhase, RuntimeWorkInput, RuntimeWorkResult, RuntimeWorkResultStalledProcess as Stalled,
    RuntimeWorkResultUiReportSkipReason as SkipReason, RuntimeWorkResultUsage,
};
use ctx::Ctx;
use domain::{ProbeProof, probe_evidence};
use fingerprint::fingerprint;
use rt_evidence::evaluationfiles::{
    PROBE_OUTPUT_CHARS, PROBE_TIMEOUT, WrittenUiTests, confined, evaluation_document, place_probe, plan_snapshot,
    read_probes, read_ui_tests, remove_ui_tests, validate_probe,
};
use rt_prompts::{
    EvaluatedScenario, EvaluationDocument, EvaluationObservation, JudgedOutcome, ObservedProbe, Receipts,
    judge_prompt, probe_writer_prompt,
};
use rt_sandbox::sandbox::CommandOptions;
use rt_workspace::{Workspace, materialize, prepare};

use crate::checks::tail;
use crate::failure::{failure, is_fatal, is_stopping};
use crate::plan::{holds, stalled, violated};
use crate::round::Round;
use crate::runner::{OWNER, private_directory};
use crate::ui_lane::{UiLane, skipped};
use crate::{answers, candidates, effort, usage};

const SUMMARY: &str = "Evaluated the candidate with probes written from the adopted plan.";

/// What an evaluation evaluates.
struct Evaluated<'w> {
    work: &'w RuntimeWorkInput,
    plan: &'w EvaluationPlan,
    document: EvaluationDocument,
    /// The build being evaluated.
    changes: Vec<Change>,
    /// The digests the control service checks the receipts against, taken of the build as it sent it.
    bound: BusinessAssessment,
    lane: Option<UiLane<'w>>,
}

/// The evaluator's workspace and what it wrote there, or received fixed.
struct Written {
    evaluator: Workspace,
    probes: Vec<EvaluationProbe>,
    ui: WrittenUiTests,
}

/// Tokens the evaluation's invocations used; None once one reported none.
struct Usage(Option<RuntimeWorkResultUsage>);

impl Usage {
    fn count(&mut self, more: Option<&RuntimeWorkResultUsage>) {
        self.0 = self.0.take().zip(more).map(|(used, more)| usage::add(&used, more));
    }
}

impl<'w> Evaluated<'w> {
    /// Refuses an evaluation without an adopted plan or an approved scope, and fixed probes outside the contract.
    fn new(work: &'w RuntimeWorkInput) -> Result<Evaluated<'w>> {
        let scope = work.analysis.get().and_then(|analysis| analysis.work_scope.as_ref());
        let (Some(plan), Some(scope)) = (work.plan.get(), scope) else {
            return Err(failure(RuntimeError::InvalidInput));
        };
        let document = evaluation_document(plan, &scope.scenarios)?;
        for probe in work.evaluation_probes.iter().flatten() {
            validate_probe(probe)?;
        }
        let changes = candidates::start_changes(work);
        let bound = BusinessAssessment {
            source_sha: work.snapshot.sha.clone(),
            plan_revision: plan.revision,
            scope_digest: fingerprint(scope)?,
            change_digest: fingerprint(&changes)?,
            check_digest: fingerprint(&candidates::recorded_checks(work))?,
            ..BusinessAssessment::default()
        };
        Ok(Evaluated { work, plan, document, changes, bound, lane: UiLane::of(work) })
    }

    fn assessment(&self, probes: &[EvaluationProbe], receipts: &[ProbeReceipt]) -> BusinessAssessment {
        BusinessAssessment { probes: probes.to_vec(), receipts: receipts.to_vec(), ..self.bound.clone() }
    }

    /// The work's result around the unchanged candidate.
    fn result(&self, round: &Round<'_>, usage: Option<RuntimeWorkResultUsage>) -> RuntimeWorkResult {
        round.result(candidates::unchanged(self.work, SUMMARY), usage)
    }
}

impl Round<'_> {
    /// Evaluates the candidate. The declared language tools are installed first: without them no evaluator starts and the
    /// phase gives no evaluation. Any failure but an unconfirmed end leaves an interrupted result without an assessment.
    pub async fn evaluate(&mut self, ctx: &Ctx, work: &RuntimeWorkInput) -> Result<RuntimeWorkResult> {
        let evaluated = Evaluated::new(work)?;
        let mut usage = Usage(Some(RuntimeWorkResultUsage::default()));
        match self.run_evaluation(ctx, &evaluated, &mut usage).await {
            Err(error) if !is_fatal(&error) => {
                Ok(RuntimeWorkResult { interrupted: Some(true), ..evaluated.result(self, usage.0) })
            }
            result => result,
        }
    }

    async fn run_evaluation(
        &mut self,
        ctx: &Ctx,
        evaluated: &Evaluated<'_>,
        usage: &mut Usage,
    ) -> Result<RuntimeWorkResult> {
        self.report(RuntimeObservationPhase::Evaluating);
        let hooks = evaluated.work.run.profile.factory.as_ref().and_then(|factory| factory.hooks.clone());
        // As after a failed `afterCreate`, nothing of the evaluation runs; the step's record says why.
        if self.install_tools(ctx, &hooks.unwrap_or_default()).await?.is_some() {
            return Ok(evaluated.result(self, usage.0.clone()));
        }
        let written = match self.obtain_probes(ctx, evaluated, usage).await? {
            Continue(written) => written,
            Break(result) => return Ok(result),
        };
        self.remaining(ctx)?;
        let mut receipts = Vec::with_capacity(written.probes.len());
        for probe in &written.probes {
            receipts.push(self.run_probe(ctx, evaluated, probe).await?);
        }

        let scenarios = evaluated.document.scenarios.iter();
        let observations: Vec<_> =
            scenarios.map(|scenario| observe(scenario, &written.probes, &receipts)).collect();
        let proven = observations.iter().all(|observed| observed.evidence == ProbeProof::Executed);
        let verdict = if proven {
            None
        } else {
            match self.judge(ctx, evaluated, &written, &receipts, &observations, usage).await? {
                Continue(verdict) => verdict,
                Break(result) => return Ok(result),
            }
        };
        self.remaining(ctx)?;

        let accepted = verdict.as_ref().is_some_and(|verdict| verdict.next == EvaluationVerdictNext::Accept);
        let assessment = BusinessAssessment { verdict, ..evaluated.assessment(&written.probes, &receipts) };
        let mut result =
            RuntimeWorkResult { business_assessment: Some(assessment), ..evaluated.result(self, usage.0.clone()) };
        // The UI test lane runs only once the verdict is complete and only after an evaluation whose candidate may go
        // on: its report is review evidence and never changes the assessment.
        if let Some(lane) = &evaluated.lane {
            let revision = evaluated.plan.revision;
            let failed = observations.iter().any(|observed| observed.evidence == ProbeProof::Failed);
            let skip = if written.ui.tests.is_empty() {
                Some(SkipReason::NoTests)
            } else if failed {
                Some(SkipReason::ScenarioFailed)
            } else if !proven && !accepted {
                Some(SkipReason::Unproven)
            } else {
                None
            };
            result.ui_report = Some(match skip {
                Some(reason) => skipped(revision, reason, written.ui),
                None => self.run_ui_tests(ctx, evaluated.work, lane, revision, written.ui).await?,
            });
        }
        Ok(result)
    }

    /// Makes the evaluator's workspace with the plan alone and either places the plan revision's fixed probes in it or
    /// has the writer write them. Breaks with the phase's result when the writer gave none.
    async fn obtain_probes(
        &self,
        ctx: &Ctx,
        evaluated: &Evaluated<'_>,
        usage: &mut Usage,
    ) -> Result<ControlFlow<RuntimeWorkResult, Written>> {
        let directory = self.root.join("evaluation");
        DirBuilder::new().mode(OWNER).create(&directory).context("make the evaluation directory")?;
        let evaluator = prepare(ctx, &directory, &plan_snapshot(&evaluated.document)?, &[]).await?;
        let work = evaluated.work;
        let fixed = work.evaluation_probes.as_deref().unwrap_or_default();
        if fixed.is_empty() {
            return self.write_probes(ctx, evaluated, evaluator, usage).await;
        }
        for probe in fixed {
            place_probe(&evaluator.path, probe)?;
        }
        // The plan revision's UI tests were fixed with its probes.
        let tests = work.evaluation_ui_tests.clone().filter(|_| evaluated.lane.is_some()).unwrap_or_default();
        let ui = WrittenUiTests { tests, refused: Vec::new() };
        Ok(Continue(Written { evaluator, probes: fixed.to_vec(), ui }))
    }

    async fn write_probes(
        &self,
        ctx: &Ctx,
        evaluated: &Evaluated<'_>,
        evaluator: Workspace,
        usage: &mut Usage,
    ) -> Result<ControlFlow<RuntimeWorkResult, Written>> {
        let document = &evaluated.document;
        let lane = evaluated.lane.as_ref();
        let factory = evaluated.work.run.profile.factory.as_ref();
        let tools = factory.and_then(|factory| factory.tools.as_ref());
        let before = evaluator.tree()?;
        let prompt = probe_writer_prompt(document, tools, lane.map(UiLane::prompt).as_ref())?;
        let schema = answers::schema("evaluationProbesOutput");
        let answer = self.invoke(ctx, &evaluator.path, effort::PROBE_WRITER, prompt, &schema, false).await?;
        // Only the evaluation directory is the writer's: any other write crossed its isolation.
        if !confined(&evaluator, &before) {
            return Ok(Break(violated(evaluated.result(self, None))));
        }
        if answer.is_stalled(ctx) {
            return Ok(Break(stalled(Stalled::Evaluating, evaluated.result(self, None))));
        }
        usage.count(answer.usage.as_ref());
        let read = || {
            answer.require_completed()?;
            let declared = answers::read_probes_output(&answer.text)?;
            let behaving = document.scenarios.iter().filter(|scenario| scenario.behavior.is_some());
            let behaving: Vec<String> = behaving.map(|scenario| scenario.scenario_id.clone()).collect();
            read_probes(&evaluator.path, &declared.probes, &behaving)
        };
        let probes = match read() {
            Ok(probes) => probes,
            Err(error) if is_stopping(&error) => return Err(error),
            // A writer without a valid output gives no evaluation at all: the control service, finding none, builds
            // again, rather than reading the missing probes as scenarios no plan could execute.
            Err(_) => return Ok(Break(evaluated.result(self, usage.0.clone()))),
        };
        let ui = match lane {
            None => WrittenUiTests::default(),
            // The runner takes the UI tests out of the workspace: the judge's holds the plan and the probes alone, so no
            // UI test reaches its feedback.
            Some(lane) => {
                let scenarios: Vec<String> =
                    document.scenarios.iter().map(|scenario| scenario.scenario_id.clone()).collect();
                let files = probes.iter().flat_map(|probe| &probe.files);
                let files: Vec<String> = files.map(|file| file.path.clone()).collect();
                let ui = read_ui_tests(&evaluator.path, lane.scope(&scenarios), &files);
                remove_ui_tests(&evaluator.path, &files)?;
                ui
            }
        };
        Ok(Continue(Written { evaluator, probes, ui }))
    }

    /// Runs one probe on the fixed base and on the candidate.
    async fn run_probe(
        &self,
        ctx: &Ctx,
        evaluated: &Evaluated<'_>,
        probe: &EvaluationProbe,
    ) -> Result<ProbeReceipt> {
        self.remaining(ctx)?;
        let digest = fingerprint(probe)?;
        let work = evaluated.work;
        let base = self.probe_side(ctx, work, &[], probe).await?;
        let candidate = self.probe_side(ctx, work, &evaluated.changes, probe).await?;
        let candidate = ProbeReceiptCandidate {
            exit_code: candidate.exit_code,
            output: candidate.output,
            status: candidate.status,
        };
        Ok(ProbeReceipt { digest, scenario_id: probe.scenario_id.clone(), ..ProbeReceipt::new(base, candidate) })
    }

    /// Runs one probe in a fresh copy of the base with the changes applied, with the same isolation, no network and no
    /// credentials as the registered checks. The outcome is the runner's own observation.
    async fn probe_side(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        changes: &[Change],
        probe: &EvaluationProbe,
    ) -> Result<ProbeReceiptBase> {
        // The copy is gone before anything else runs, so no later process can see it.
        let directory = private_directory(self.root, "probe-").context("make the probe's directory")?;
        // A probe drives behavior; without the repository metadata it cannot tell the candidate from the base by its
        // uncommitted diff instead.
        let copy = materialize(ctx, directory.path(), &work.snapshot, changes)?;
        place_probe(&copy, probe)?;
        let options = CommandOptions {
            timeout: self.remaining(ctx)?.min(PROBE_TIMEOUT),
            loopback: true,
            tools: self.tools.clone(),
            ..CommandOptions::default()
        };
        let exit = self.options.isolation.command(ctx, &copy, &probe.command, options).await?;
        if !exit.terminated {
            return Err(failure(RuntimeError::OutcomeUnknown));
        }
        let code = exit.code.filter(|_| !exit.aborted && !exit.timed_out && !exit.overflow);
        let status = match code {
            None => ProbeReceiptBaseStatus::Unknown,
            Some(0) => ProbeReceiptBaseStatus::Passed,
            Some(_) => ProbeReceiptBaseStatus::Failed,
        };
        let output = exit.stdout + &exit.stderr;
        Ok(ProbeReceiptBase {
            exit_code: code.map(i64::from),
            output: tail(&output, PROBE_OUTPUT_CHARS).to_owned(),
            status,
        })
    }

    /// Asks the read-only judge what follows receipts that do not prove every scenario. One without a valid choice leaves
    /// none, and the control service rebuilds. Breaks with the phase's result when the judge stalled or crossed its
    /// isolation.
    async fn judge(
        &self,
        ctx: &Ctx,
        evaluated: &Evaluated<'_>,
        written: &Written,
        receipts: &[ProbeReceipt],
        observations: &[EvaluationObservation],
        usage: &mut Usage,
    ) -> Result<ControlFlow<RuntimeWorkResult, Option<EvaluationVerdict>>> {
        let before = written.evaluator.tree()?;
        let prompt = judge_prompt(&evaluated.document, observations)?;
        let schema = answers::schema("evaluationVerdict");
        let answer = self.invoke(ctx, &written.evaluator.path, effort::JUDGE, prompt, &schema, true).await?;
        if !holds(&written.evaluator, &before) {
            return Ok(Break(violated(evaluated.result(self, None))));
        }
        // A judge that stalled leaves the probes it was given and their receipts, so the plan revision keeps the probes
        // its first evaluation wrote; its UI tests are kept with them, though none ran.
        if answer.is_stalled(ctx) {
            let ui = evaluated.lane.is_some().then(|| written.ui.clone());
            let result = RuntimeWorkResult {
                business_assessment: Some(evaluated.assessment(&written.probes, receipts)),
                ui_report: ui.map(|ui| skipped(evaluated.plan.revision, SkipReason::NotRun, ui)),
                ..evaluated.result(self, None)
            };
            return Ok(Break(stalled(Stalled::Evaluating, result)));
        }
        usage.count(answer.usage.as_ref());
        match answer.require_completed() {
            Err(error) if is_stopping(&error) => Err(error),
            Err(_) => Ok(Continue(None)),
            Ok(()) => Ok(Continue(answers::read_verdict(&answer.text).ok())),
        }
    }
}

/// What the judge learns of a scenario. What a probe printed comes from the base and the candidate code, so it can carry
/// their code and changed paths: the evaluator never sees it, only each side's status and exit code.
fn observe(
    scenario: &EvaluatedScenario,
    probes: &[EvaluationProbe],
    receipts: &[ProbeReceipt],
) -> EvaluationObservation {
    let run = probes.iter().zip(receipts).find(|(probe, _)| probe.scenario_id == scenario.scenario_id);
    let outcome = |status, exit_code| JudgedOutcome { status, exit_code };
    EvaluationObservation {
        scenario_id: scenario.scenario_id.clone(),
        probe: run.map(|(probe, _)| ObservedProbe {
            files: probe.files.iter().map(|file| file.path.clone()).collect(),
            command: probe.command.clone(),
        }),
        receipts: run.map(|(_, receipt)| Receipts {
            base: outcome(receipt.base.status, receipt.base.exit_code),
            candidate: outcome(receipt.candidate.status, receipt.candidate.exit_code),
        }),
        evidence: probe_evidence(scenario.behavior, run.map(|(_, receipt)| receipt)),
    }
}
