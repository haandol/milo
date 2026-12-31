//! Carries one permitted path of a profile's frozen within-stage workflow in the round's workspace and time. Artifact
//! values are delivered from step to step explicitly; the observations attest what was delivered, what was publicly
//! answered and which checks ran, not private reasoning.

use std::collections::BTreeMap;
use std::slice::from_ref;

use base::Result;
use cruntime::{
    Candidate, Change, Check, ProbeReceiptBaseStatus as CheckStatus, RuntimeError,
    RuntimeObservationPhase as Phase, RuntimeWorkInput, RuntimeWorkResult,
    RuntimeWorkResultStalledProcess as Stalled, RuntimeWorkResultUsage as Usage, Workflow, WorkflowHandoff,
};
use ctx::Ctx;
use domain::{
    CheckResult, DevelopmentCheck, Stage, WorkflowObservation, WorkflowProfile, WorkflowStep, change_checks_held,
    check_identity, validate_workflow_execution, workflow_dispatch,
};
use fingerprint::fingerprint;
use jsjson::{Value, to_value};
use rt_codex::appserver::{AfterTurn, Turn};
use rt_evidence::workflowartifacts::{
    Artifact, CHANGE_CANDIDATE, DEVELOPMENT_CHECK_RESULTS, candidate_artifact, candidate_artifacts,
    checkable_answer, delivered, fixed_artifacts, input_bindings, is_public, new_artifact, output_bindings,
    source_digest,
};
use rt_prompts::{WorkOptions, WorkflowContext, work_prompt};
use rt_workspace::{Tree, Workspace, unchanged_source};
use serde::Serialize;

use crate::answers::{self, StepAnswer, StepArtifact};
use crate::checks::CheckRun;
use crate::failure::{failure, is_fatal};
use crate::model::{Answer, Thread};
use crate::plan::{holds, stalled};
use crate::round::Round;
use crate::usage::{self, KnownUsage};
use crate::work::{MODIFYING_STALLED, input_requested_change, is_scope_changed};
use crate::{candidates, effort, fixed_files};

const READING_STALLED: &str = "A read-only workflow step wrote nothing for the stall period and was stopped.";

/// The check results that still describe the current source, by check in the order the checks were first recorded.
#[derive(Default)]
struct CheckEvidence(Vec<(Check, Vec<CheckResult>)>);

impl CheckEvidence {
    fn clear(&mut self) {
        self.0.clear();
    }

    /// Adds a check's latest results. As many of its results are kept as the profile registers the check; one it does not
    /// register keeps them all.
    fn record(&mut self, registered: &[Check], check: &Check, latest: &[CheckResult]) {
        let is_same = |other: &Check| {
            check_identity(&other.name, &other.command) == check_identity(&check.name, &check.command)
        };
        let at = self.0.iter().position(|(recorded, _)| is_same(recorded)).unwrap_or_else(|| {
            self.0.push((check.clone(), Vec::new()));
            self.0.len() - 1
        });
        let results = &mut self.0[at].1;
        results.extend_from_slice(latest);
        let most = registered.iter().filter(|other| is_same(other)).count();
        if most > 0 {
            results.drain(..results.len().saturating_sub(most));
        }
    }

    fn results(&self) -> Vec<CheckResult> {
        self.0.iter().flat_map(|(_, results)| results).cloned().collect()
    }
}

/// A workflow as it is carried.
struct Execution<'e, 'r> {
    round: &'e mut Round<'r>,
    workspace: &'e mut Workspace,
    work: &'e RuntimeWorkInput,
    workflow: &'e Workflow,
    /// What the domain judges the path against.
    profile: WorkflowProfile,
    /// The checks of the factory definition confirmed before an import.
    verified: Option<Vec<DevelopmentCheck>>,
    observations: Vec<WorkflowObservation>,
    /// The artifacts the next step may receive.
    available: BTreeMap<String, Artifact>,
    /// The last candidate a step delivered.
    candidate: Option<Candidate>,
    /// The actual changes after the last modifying step.
    changes: Vec<Change>,
    /// The tree the current change candidate was observed on; None while there is none.
    source: Option<Tree>,
    checked: CheckEvidence,
    /// A read-only step changed its workspace, which its read-only mount should have made impossible.
    breached: bool,
    /// What the ended steps used together; None once one of them reported nothing.
    total: Option<Usage>,
    /// The total with what the running step is known to have used.
    usage: KnownUsage,
}

/// A step's model process that ended.
struct Invocation {
    inputs: Vec<Artifact>,
    /// The tree the step started from.
    before: Tree,
    read_only: bool,
    answer: Answer,
    review: Option<Review>,
}

/// The checks of a step that ran after a turn while the session was stopped.
struct Review {
    turn: i64,
    tree: Tree,
    /// Every required check ran.
    complete: bool,
}

/// How a step whose answer was accepted leaves the workflow.
enum Settled {
    Completed,
    /// The step reports that the work needs a contract outside the reviewed scope.
    OutOfScope(Box<Candidate>),
}

/// The value of a public artifact a step reports.
#[derive(Serialize)]
struct Summary<'a> {
    summary: &'a str,
}

/// The value of the artifact that hands a change's check results on.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckResults<'a> {
    checks: Vec<CheckResult>,
    source_digest: &'a Option<String>,
}

fn by_id(artifacts: impl IntoIterator<Item = Artifact>) -> BTreeMap<String, Artifact> {
    artifacts.into_iter().map(|artifact| (artifact.id.clone(), artifact)).collect()
}

fn ids(artifacts: &[Artifact]) -> Vec<String> {
    artifacts.iter().map(|artifact| artifact.id.clone()).collect()
}

fn contains(ids: &[String], id: &str) -> bool {
    ids.iter().any(|other| other == id)
}

fn invalid() -> base::Error {
    failure(RuntimeError::InvalidInput)
}

fn not_ready() -> base::Error {
    failure(RuntimeError::NotReady)
}

impl Round<'_> {
    /// Carries the workflow of the run's stage. A change run that is stopped leaves its actual changes with the checks
    /// that still describe them, and another kind its last candidate, both interrupted. A change whose path ended because
    /// a required check failed is not interrupted: the controller repairs from it.
    pub async fn workflow(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        workflow: &Workflow,
        workspace: &mut Workspace,
    ) -> Result<RuntimeWorkResult> {
        let profile = &work.run.profile;
        let mut execution = Execution {
            verified: self.verified_checks(),
            available: fixed_artifacts(work)?,
            changes: workspace.changes()?,
            profile: WorkflowProfile {
                stages: profile.stages.clone(),
                checks: profile.checks.clone(),
                limits: profile.limits.clone(),
                workflow: Some(to_value(workflow)?),
            },
            round: self,
            workspace,
            work,
            workflow,
            observations: Vec::new(),
            candidate: None,
            source: None,
            checked: CheckEvidence::default(),
            breached: false,
            total: Some(Usage::default()),
            usage: KnownUsage::default(),
        };
        match execution.run(ctx).await {
            Err(error) if !is_fatal(&error) => execution.stop(ctx, error),
            ended => ended,
        }
    }
}

impl Execution<'_, '_> {
    fn kind(&self) -> Stage {
        self.work.run.kind
    }

    /// The step that follows what was observed. The contract names no way to select a branch, so it is the first one the
    /// workflow declares.
    fn next_step(&self) -> Result<Option<WorkflowStep>> {
        Ok(workflow_dispatch(&self.profile, self.kind(), &self.observations)?.into_iter().next())
    }

    async fn run(&mut self, ctx: &Ctx) -> Result<RuntimeWorkResult> {
        let mut next = self.next_step()?;
        while let Some(step) = next {
            if let Some(ended) = self.carry(ctx, &step).await? {
                return Ok(ended);
            }
            next = self.next_step()?;
            if let Some(next) = &next {
                self.hand_over(&step.id, &next.id)?;
            }
        }
        self.finish(ctx)
    }

    /// Carries one step; a stall, and an answer that needs another scope, end the workflow with a result.
    async fn carry(&mut self, ctx: &Ctx, step: &WorkflowStep) -> Result<Option<RuntimeWorkResult>> {
        self.round.remaining(ctx)?;
        let inputs = delivered(&step.inputs, &self.available)?;
        let before = self.workspace.tree()?;
        if self.source.as_ref().is_some_and(|source| !unchanged_source(source, &before)) {
            self.checked.clear();
            return Err(invalid());
        }
        let read_only = self.kind() != Stage::Change || !contains(&step.outputs, CHANGE_CANDIDATE);
        if !read_only {
            // Even a new candidate with identical bytes starts fresh check evidence, as the graph requires.
            self.checked.clear();
            self.source = None;
        }
        let mut observation = WorkflowObservation {
            step_id: step.id.clone(),
            inputs: ids(&inputs),
            input_artifacts: Some(input_bindings(&inputs)),
            output_artifacts: Some(Vec::new()),
            source_digest: Some(source_digest(self.source.as_ref().unwrap_or(&before))?),
            ..WorkflowObservation::default()
        };
        if self.kind() == Stage::Change {
            self.round.report(if read_only { Phase::Evaluating } else { Phase::Modifying });
        }
        let prompt = self.prompt(step, &inputs, read_only)?;
        let (answer, review) = if read_only {
            (self.read(ctx, step, prompt).await?, None)
        } else {
            self.modify(ctx, step, prompt, &mut observation).await?
        };
        if self.kind() == Stage::Change && answer.is_stalled(ctx) {
            return self.stall(read_only, &before).map(Some);
        }
        let used = self.total.take().zip(answer.usage.as_ref());
        self.total = used.map(|(total, used)| usage::add(&total, used)).filter(usage::is_known);
        self.usage.set(self.total.clone());
        let invocation = Invocation { inputs, before, read_only, answer, review };
        let settled = self.settle(ctx, step, invocation, &mut observation).await;
        self.observations.push(observation);
        Ok(match settled? {
            Settled::Completed => None,
            Settled::OutOfScope(candidate) => Some(self.result(*candidate)),
        })
    }

    fn prompt(&self, step: &WorkflowStep, inputs: &[Artifact], read_only: bool) -> Result<String> {
        let touches = |edge: &&WorkflowHandoff| edge.from == step.id || edge.to == step.id;
        let handoffs: Vec<_> = self.workflow.handoffs.iter().filter(touches).cloned().collect();
        let workflow = WorkflowContext { step, artifacts: inputs, handoffs: &handoffs, read_only };
        let options = WorkOptions { workflow: Some(workflow), verified_checks: self.verified.as_deref() };
        work_prompt(self.work, &options)
    }

    /// Invokes the model for a step that may change nothing.
    async fn read(&self, ctx: &Ctx, step: &WorkflowStep, prompt: String) -> Result<Answer> {
        let (effort, schema) = (effort::of_stage(self.kind()), answers::step_schema(self.kind(), step));
        self.round.invoke(ctx, &self.workspace.path, effort, prompt, &schema, true).await
    }

    /// Runs the thread of a step that modifies the workspace, with the step's checks after each turn, and answers the
    /// checks that describe what its last turn left.
    async fn modify(
        &mut self,
        ctx: &Ctx,
        step: &WorkflowStep,
        prompt: String,
        observation: &mut WorkflowObservation,
    ) -> Result<(Answer, Option<Review>)> {
        // A step that ends with an error still reports what its session was known to use.
        let (usage, total) = (self.usage.clone(), self.total.clone());
        let thread = Thread {
            work: self.work,
            prompt,
            schema: answers::step_schema(self.kind(), step),
            timeout: self.round.remaining(ctx)?,
            on_usage: Box::new(move |session| {
                usage.set(total.as_ref().zip(session).map(|(total, session)| usage::add(total, session)));
            }),
        };
        let path = self.workspace.path.clone();
        let mut turns = Turns {
            round: self.round,
            workspace: self.workspace,
            registered: &self.work.run.profile.checks,
            step,
            observation,
            observations: &mut self.observations,
            changes: &mut self.changes,
            checked: &mut self.checked,
            review: None,
        };
        let conversation = self.round.converse(ctx, &path, thread, &mut turns).await;
        // Checks of an earlier turn, or of a session that ended in an error, say nothing about the tree that was left.
        let holds =
            |review: &Review| conversation.as_ref().is_ok_and(|ended| ended.reviewed && review.turn == ended.turns);
        let review = turns.review.take().filter(holds);
        if review.is_none() {
            self.checked.clear();
            observation.checks.clear();
        }
        let conversation = conversation?;
        self.round.keep_rate_limits(&conversation);
        let input_requested = StepAnswer { candidate: Some(input_requested_change()), artifacts: Vec::new() };
        Ok((Answer::of_conversation(conversation, &input_requested)?, review))
    }

    /// The result of a round whose step wrote nothing for the stall period: this round only ends, and the controller
    /// repairs from the stall. A modifying step leaves its actual changes without checks, as a build without a workflow
    /// does. A read-only one leaves the earlier steps' changes with the checks that still describe them, and its own usage
    /// is not added; when it changed its workspace as well, it crossed its read-only mount instead.
    fn stall(&mut self, read_only: bool, before: &Tree) -> Result<RuntimeWorkResult> {
        if !read_only {
            let candidate = candidates::change(self.workspace.changes()?, Vec::new(), MODIFYING_STALLED, false);
            return Ok(stalled(Stalled::Modifying, self.result(candidate)));
        }
        if !holds(self.workspace, before) {
            return Err(self.breach());
        }
        let checks = candidates::candidate_checks(self.held_checks());
        let candidate = candidates::change(self.changes.clone(), checks, READING_STALLED, false);
        Ok(stalled(Stalled::Evaluating, self.result(candidate)))
    }

    /// Notes that a read-only step crossed its isolation: nothing checked before still counts.
    fn breach(&mut self) -> base::Error {
        self.breached = true;
        self.checked.clear();
        invalid()
    }

    /// The results that describe the current change candidate; none without one.
    fn held_checks(&self) -> Vec<CheckResult> {
        self.source.as_ref().map(|_| self.checked.results()).unwrap_or_default()
    }

    /// Accepts what a step's process left and answered, runs the step's checks unless they already ran on exactly this
    /// source, and makes its outputs available.
    async fn settle(
        &mut self,
        ctx: &Ctx,
        step: &WorkflowStep,
        invocation: Invocation,
        observation: &mut WorkflowObservation,
    ) -> Result<Settled> {
        let Invocation { inputs, before, read_only, answer, review } = invocation;
        // A read-only step's workspace is mounted without write access: any path it changed, an ignored one included, or
        // a tree it left unreadable, means that isolation did not hold.
        let after = match self.workspace.tree() {
            Err(error) if read_only => {
                self.breach();
                return Err(error);
            }
            tree => tree?,
        };
        if read_only {
            if before != after {
                return Err(self.breach());
            }
        } else {
            self.changes = self.workspace.changes()?;
        }
        let StepAnswer { candidate, artifacts } = self.read_answer(&answer)?;
        let is_out_of_scope = candidate.as_ref().is_some_and(is_scope_changed);
        if candidate.is_some() && (is_out_of_scope || contains(&step.outputs, candidate_artifact(self.kind()))) {
            self.candidate.clone_from(&candidate);
        }
        answer.require_completed()?;
        self.round.remaining(ctx)?;
        if let Some(candidate) = candidate.as_ref().filter(|candidate| candidate.kind == Stage::Ontology) {
            self.round.validate_ontology(ctx, &self.workspace.path, candidate).await?;
        }

        let outputs = produced(step, candidate.as_ref(), &artifacts)?;
        observation.outputs = ids(&outputs);
        observation.output_artifacts = Some(output_bindings(&outputs));
        self.available = by_id(inputs.into_iter().chain(outputs));
        let is_checked = review.is_some_and(|review| review.complete && review.tree == after);
        let has_change = self.available.contains_key(CHANGE_CANDIDATE);
        observation.source_digest = Some(if !read_only && has_change {
            source_digest(self.source.insert(after))?
        } else {
            source_digest(self.source.as_ref().unwrap_or(&after))?
        });
        // The controller returns a change that needs another contract to the confirmation of its decision.
        if let Some(mut candidate) = candidate.filter(|_| is_out_of_scope) {
            candidate.checks = Some(candidates::candidate_checks(self.held_checks()));
            return Ok(Settled::OutOfScope(Box::new(candidate)));
        }
        let is_missing = |id: &&String| *id != DEVELOPMENT_CHECK_RESULTS && !observation.outputs.contains(id);
        if step.outputs.iter().any(|id| is_missing(&id)) {
            return Err(not_ready());
        }
        let is_checkable = has_change && self.source.is_some();
        if !step.required_checks.is_empty() && !is_checkable {
            return Err(not_ready());
        }
        if !is_checked {
            if !read_only {
                self.checked.clear();
                observation.checks.clear();
            }
            self.check(ctx, step, observation).await?;
        }
        if is_checkable && contains(&step.outputs, DEVELOPMENT_CHECK_RESULTS) {
            let results =
                CheckResults { checks: self.checked.results(), source_digest: &observation.source_digest };
            let results = new_artifact(DEVELOPMENT_CHECK_RESULTS, &results)?;
            observation.outputs.push(results.id.clone());
            observation.output_artifacts.get_or_insert_default().extend(output_bindings(from_ref(&results)));
            self.available.insert(results.id.clone(), results);
        }
        self.round.remaining(ctx)?;
        Ok(Settled::Completed)
    }

    /// Reads a step's answer. Its candidate is completed with what the runner knows; one of a change carries the actual
    /// changes, and no check until the runner's own ran.
    fn read_answer(&self, answer: &Answer) -> Result<StepAnswer> {
        let files = &self.work.snapshot.files;
        let read = answers::parse(&answer.text).and_then(|mut value| {
            fixed_files::cite(&mut value, files);
            answers::read_step_answer(self.kind(), &value)
        });
        let mut read = read.map_err(|malformed| answer.unread(malformed))?;
        if let Some(candidate) = &mut read.candidate {
            self.round.complete(candidate, files);
            if candidate.kind == Stage::Change {
                candidate.changes = Some(self.changes.clone());
                candidate.checks = Some(Vec::new());
            }
        }
        Ok(read)
    }

    /// Runs the step's required checks on the current source.
    async fn check(&mut self, ctx: &Ctx, step: &WorkflowStep, observation: &mut WorkflowObservation) -> Result<()> {
        for check in &step.required_checks {
            let run = self.round.run_checks(ctx, &self.workspace.path, from_ref(check)).await?;
            // Compared after each command: another check must not be able to restore a source this one changed.
            match &self.source {
                Some(source) if self.workspace.keeps(source)? => self.workspace.rebase(source.clone())?,
                _ => {
                    self.checked.clear();
                    observation.checks.clear();
                    return Err(invalid());
                }
            }
            self.checked.record(&self.work.run.profile.checks, check, &run.results);
            observation.checks.extend(run.results);
            self.round.remaining(ctx)?;
        }
        Ok(())
    }

    /// Leaves available only what the handoff between the steps carries. A change that is not handed over takes its checks
    /// with it.
    fn hand_over(&mut self, from: &str, to: &str) -> Result<()> {
        let edge = self.workflow.handoffs.iter().find(|edge| edge.from == from && edge.to == to);
        let handed = edge.map(|edge| &*edge.artifacts).unwrap_or_default();
        self.available = by_id(delivered(handed, &self.available)?);
        if !contains(handed, CHANGE_CANDIDATE) {
            self.source = None;
            self.checked.clear();
        }
        Ok(())
    }

    /// The result of a path that ended as the workflow declares, with the candidate the last step made available.
    fn finish(&mut self, ctx: &Ctx) -> Result<RuntimeWorkResult> {
        let kind = self.kind();
        validate_workflow_execution(&self.profile, kind, &self.observations)?;
        let id = candidate_artifact(kind);
        let artifact = self.available.get(id).ok_or_else(not_ready)?;
        let mut candidate = answers::read_candidate(artifact.value.clone())?;
        self.candidate = Some(candidate.clone());
        // The artifacts that restate a part of the candidate must be those of this candidate.
        for (part, value) in candidate_artifacts(&candidate)? {
            let digest = fingerprint(&value)?;
            if part != id && self.available.get(part).is_none_or(|artifact| artifact.digest != digest) {
                return Err(not_ready());
            }
        }
        if kind == Stage::Change {
            let results = self.checked.results();
            let is_held = match &self.source {
                Some(source) => self.workspace.keeps(source)? && change_checks_held(&self.profile.checks, &results),
                None => false,
            };
            if !is_held {
                self.checked.clear();
                return Err(not_ready());
            }
            candidate.checks = Some(candidates::candidate_checks(results));
            self.candidate = Some(candidate.clone());
        }
        self.round.remaining(ctx)?;
        Ok(self.result(candidate))
    }

    /// The result of a workflow that `error` stopped.
    fn stop(&mut self, ctx: &Ctx, error: base::Error) -> Result<RuntimeWorkResult> {
        let candidate = self.candidate.take();
        if self.kind() != Stage::Change {
            let result = self.result(candidate.ok_or(error)?);
            return Ok(RuntimeWorkResult { interrupted: Some(true), ..result });
        }
        let candidate = candidate.filter(|candidate| candidate.kind == Stage::Change);
        let is_out_of_scope = candidate.as_ref().is_some_and(is_scope_changed);
        let checks = self.checked.results();
        // A check that failed on the candidate's own source is what the path established, not an interruption.
        let has_failed = match &self.source {
            Some(source) if !self.breached && !self.round.is_over(ctx) => {
                self.workspace.keeps(source)?
                    && checks.iter().any(|check| check.status == CheckStatus::Failed)
                    && candidate.is_some()
                    && !is_out_of_scope
            }
            _ => false,
        };
        let summary = candidate.and_then(|candidate| candidate.summary);
        let summary = summary.as_deref().unwrap_or("Work stopped before the workflow completed.");
        let checks = candidates::candidate_checks(checks);
        let stopped = candidates::change(self.changes.clone(), checks, summary, is_out_of_scope);
        Ok(RuntimeWorkResult {
            interrupted: (!has_failed).then_some(true),
            isolation_violated: self.breached.then_some(true),
            ..self.result(stopped)
        })
    }

    fn result(&self, candidate: Candidate) -> RuntimeWorkResult {
        RuntimeWorkResult {
            workflow_observations: Some(self.observations.clone()),
            ..self.round.result(candidate, self.usage.get())
        }
    }
}

/// The artifacts a step's answer delivers, in the order the step declares its outputs. A public artifact the step does
/// not declare, one of the workflow's own, or a second value of one is refused.
fn produced(
    step: &WorkflowStep,
    candidate: Option<&Candidate>,
    reported: &[StepArtifact],
) -> Result<Vec<Artifact>> {
    let mut values: BTreeMap<&str, Value> = match candidate {
        Some(candidate) => candidate_artifacts(candidate)?,
        None => BTreeMap::new(),
    };
    for StepArtifact { id, summary } in reported {
        if !is_public(step, id) || values.insert(id, to_value(&Summary { summary })?).is_some() {
            return Err(invalid());
        }
    }
    let output = |id: &String| values.get(id.as_str()).map(|value| new_artifact(id, value));
    step.outputs.iter().filter_map(output).collect()
}

/// What follows each turn of a modifying step.
struct Turns<'t, 'r> {
    round: &'t Round<'r>,
    workspace: &'t mut Workspace,
    /// The checks the profile registers.
    registered: &'t [Check],
    step: &'t WorkflowStep,
    observation: &'t mut WorkflowObservation,
    observations: &'t mut Vec<WorkflowObservation>,
    changes: &'t mut Vec<Change>,
    checked: &'t mut CheckEvidence,
    /// The last turn whose checks ran; None when they did not run after the last one.
    review: Option<Review>,
}

#[async_trait::async_trait]
impl AfterTurn for Turns<'_, '_> {
    async fn after_turn(&mut self, ctx: &Ctx, turn: Turn) -> Result<Option<String>> {
        self.review = None;
        self.checked.clear();
        self.observation.checks.clear();
        if self.step.required_checks.is_empty() || !self.is_checkable(&turn.text) {
            return Ok(None);
        }
        // The actual change is taken before any check runs, as after a one-shot invocation.
        let (changes, tree) = self.workspace.changes_and_tree()?;
        *self.changes = changes;
        let mut run = CheckRun::default();
        let mut complete = true;
        for (index, check) in self.step.required_checks.iter().enumerate() {
            let latest = self.round.run_checks(ctx, &self.workspace.path, from_ref(check)).await?;
            if !self.workspace.keeps(&tree)? {
                self.checked.clear();
                // The step was invoked and observed, as when its checks follow a one-shot invocation.
                self.observations.push(self.observation.clone());
                return Err(invalid());
            }
            self.checked.record(self.registered, check, &latest.results);
            run.results.extend(latest.results);
            run.outputs.extend(latest.outputs);
            if self.round.is_over(ctx) {
                complete = index + 1 == self.step.required_checks.len();
                break;
            }
        }
        // What a check printed is for the next turn only; it never enters the observation.
        self.observation.checks.clone_from(&run.results);
        // What the checks left behind stays out of the candidate and of the next turn's change.
        self.workspace.rebase(tree.clone())?;
        self.review = Some(Review { turn: turn.number, tree, complete });
        if turn.last || !complete || candidates::all_passed(&run.results) || self.round.is_over(ctx) {
            return Ok(None);
        }
        self.round.report(Phase::Modifying);
        run.continuation(turn.number + 1).map(Some)
    }
}

impl Turns<'_, '_> {
    /// Whether a turn's answer is one the step's checks are due for. Any other answer ends the session and is judged once
    /// it is gone.
    fn is_checkable(&self, text: &str) -> bool {
        let Ok(value) = jsjson::parse(text) else { return false };
        let answer = answers::read_step_answer(Stage::Change, &value);
        answer.is_ok_and(|answer| checkable_answer(self.step, answer.candidate.as_ref(), &answer.artifact_ids()))
    }
}
