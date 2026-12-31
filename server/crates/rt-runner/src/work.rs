//! Carries the work of a round: the build of a change run, or a run of any other kind, with or without a workflow. What
//! the round observed before it was stopped is still its result, so work that was paid for is not lost.

use base::Result;
use cruntime::{
    Candidate, Change, HookResult, HookResultHook as Hook, HookResultStatus as HookStatus, RuntimeError,
    RuntimeObservationPhase as Phase, RuntimeWorkInput, RuntimeWorkResult, RuntimeWorkResultScreen as Screen,
    RuntimeWorkResultStalledProcess as Stalled, RuntimeWorkResultUsage as Usage,
};
use ctx::Ctx;
use domain::Stage;
use rt_codex::appserver::{AfterTurn, Conversation, Turn};
use rt_prompts::{WorkOptions, work_prompt};
use rt_workspace::{RoundOptions, Workspace, open_round, prepare};

use crate::checks::CheckRun;
use crate::failure::{failure, is_fatal};
use crate::model::{Answer, Thread};
use crate::plan::stalled;
use crate::round::Round;
use crate::usage::KnownUsage;
use crate::{answers, candidates, effort, fixed_files};

/// The summary of a change whose last turn asked for user input or an approval: nobody answers it, so the turn is ended
/// without either.
pub const INPUT_REQUESTED_SUMMARY: &str = "Codex asked for user input or an approval. The turn ended without either \
                                           and the round continued with the workspace it left.";

/// The summary of a change whose modifying process stalled.
pub(crate) const MODIFYING_STALLED: &str =
    "The modifying process wrote nothing for the stall period and was stopped.";

/// What the round knows of work that has not ended: what is left of it when it is stopped.
#[derive(Default)]
struct Progress {
    candidate: Option<Candidate>,
    /// The changes last read from a change run's workspace.
    changes: Option<Vec<Change>>,
    usage: KnownUsage,
}

impl Round<'_> {
    /// Works the round's task in a workspace of its own, or a build in its request's cached one, which `opened` keeps for
    /// the steps that close the round.
    ///
    /// Work stopped early leaves an interrupted result of what it was seen to do: the candidate of an import, an ontology
    /// or a review, or the actual changes of a build without its checks. Only an unconfirmed end, and a failure before
    /// there is anything to return, are errors.
    pub async fn perform(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        opened: &mut Option<Workspace>,
    ) -> Result<RuntimeWorkResult> {
        let mut progress = Progress::default();
        let error = match self.attempt(ctx, work, opened, &mut progress).await {
            Err(error) if !is_fatal(&error) => error,
            ended => return ended,
        };
        let candidate = match progress.candidate {
            Some(candidate) if matches!(candidate.kind, Stage::Baseline | Stage::Ontology | Stage::Review) => {
                candidate
            }
            candidate => {
                let Some(workspace) = opened.as_ref().filter(|_| work.run.kind == Stage::Change) else {
                    return Err(error);
                };
                let changes = progress.changes.map_or_else(|| workspace.changes(), Ok)?;
                let scope_changed = candidate.is_some_and(|candidate| is_scope_changed(&candidate));
                candidates::change(changes, Vec::new(), "Work stopped before the build completed.", scope_changed)
            }
        };
        let result = self.result(candidate, progress.usage.get());
        Ok(RuntimeWorkResult { interrupted: Some(true), ..result })
    }

    async fn attempt(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        opened: &mut Option<Workspace>,
        progress: &mut Progress,
    ) -> Result<RuntimeWorkResult> {
        let workspace = opened.insert(self.open_workspace(ctx, work).await?);
        let kind = work.run.kind;
        if kind == Stage::Review {
            let reviewed = work.review.as_ref().map(|review| &review.review_id);
            if reviewed.is_none() || reviewed != work.run.review_id.as_ref() {
                return Err(failure(RuntimeError::NotReady));
            }
        }
        // A baseline's factory definition is verified first, so the import knows which checks were confirmed.
        if kind == Stage::Baseline
            && let Some(definition) = &work.factory_verification
        {
            self.factory = Some(self.verify_factory(ctx, work, definition).await?);
        }
        // The declared language tools come first, then the preparation hooks; a failed or timed-out step ends the round
        // before Codex, with its evidence.
        let limits = self.steps.hooks.clone().unwrap_or_default();
        let mut failed = self.install_tools(ctx, &limits).await?;
        if failed.is_none() {
            failed = self.prepare_workspace(ctx, workspace).await?;
        }
        if let Some(failed) = failed {
            let candidate = candidates::change(workspace.changes()?, Vec::new(), &not_started(&failed), false);
            let unused = Usage { total_tokens: Some(0), turns: Some(0), ..Usage::default() };
            return Ok(self.result(candidate, Some(unused)));
        }

        let workflow = work.run.profile.workflow.as_ref().filter(|_| kind != Stage::Review);
        let result = match (workflow, kind) {
            (Some(workflow), _) => {
                self.after_run_due = kind == Stage::Change;
                self.workflow(ctx, work, workflow, workspace).await?
            }
            (None, Stage::Change) => self.build(ctx, work, workspace, progress).await?,
            (None, _) => self.prepare_candidate(ctx, work, workspace, progress).await?,
        };
        if result.stalled == Some(true) {
            return Ok(result);
        }
        // The work is complete: what fails after it only interrupts its result.
        match self.observe(ctx, work, workspace, &result).await {
            Ok(screens) => Ok(RuntimeWorkResult { screens, ..result }),
            Err(error) if is_fatal(&error) => Err(error),
            Err(_) => Ok(RuntimeWorkResult { interrupted: Some(true), ..result }),
        }
    }

    async fn open_workspace(&mut self, ctx: &Ctx, work: &RuntimeWorkInput) -> Result<Workspace> {
        let (root, options, run) = (self.root, self.options, &work.run);
        let changes = candidates::start_changes(work);
        if run.kind != Stage::Change {
            return prepare(ctx, root, &work.snapshot, &changes).await;
        }
        let round = &mut *self;
        let options = RoundOptions {
            root,
            cache_root: options.workspace_cache.as_deref(),
            key: run.request_id.as_ref().unwrap_or(&run.id),
            snapshot: &work.snapshot,
            changes: &changes,
            continuing: !run.attempts.is_empty(),
            discard: Some(Box::new(|ctx, workspace| {
                Box::pin(async move { round.before_replacement(&ctx, &workspace).await })
            })),
        };
        let opened = open_round(ctx, options).await?;
        self.cache = Some(opened.cache);
        Ok(opened.workspace)
    }

    /// Runs the `afterRun` that is still due and captures the declared previews of a change as review evidence.
    async fn observe(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        workspace: &mut Workspace,
        result: &RuntimeWorkResult,
    ) -> Result<Option<Vec<Screen>>> {
        self.after_run(ctx, workspace).await?;
        let changes = result.candidate.changes.as_deref().unwrap_or_default();
        if result.candidate.kind != Stage::Change || changes.is_empty() || result.interrupted == Some(true) {
            return Ok(None);
        }
        self.capture_screens(ctx, work, changes).await
    }

    /// Builds a change without a workflow: one thread whose every turn is followed by the registered checks, which the
    /// candidate then carries with the actual changes.
    async fn build(
        &mut self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        workspace: &mut Workspace,
        progress: &mut Progress,
    ) -> Result<RuntimeWorkResult> {
        self.report(Phase::Modifying);
        let prompt = work_prompt(work, &WorkOptions::default())?;
        let usage = progress.usage.clone();
        let thread = Thread {
            work,
            prompt,
            schema: answers::candidate_schema(Stage::Change),
            timeout: self.remaining(ctx)?,
            on_usage: Box::new(move |session| usage.set(session.cloned())),
        };
        self.after_run_due = true;
        let path = workspace.path.clone();
        let mut turns = Turns { round: self, work, workspace, changes: &mut progress.changes, review: None };
        let conversation = self.converse(ctx, &path, thread, &mut turns).await?;
        let review = turns.review.filter(|review| conversation.reviewed && review.turn == conversation.turns);
        self.keep_rate_limits(&conversation);
        let answer = Answer::of_conversation(conversation, &input_requested_change())?;
        // A modifier that wrote nothing for the stall period stops this round only: its actual changes are returned
        // without checks, so the controller counts the round and repairs from the stall.
        if answer.is_stalled(ctx) {
            let candidate = candidates::change(workspace.changes()?, Vec::new(), MODIFYING_STALLED, false);
            return Ok(stalled(Stalled::Modifying, self.result(candidate, progress.usage.get())));
        }
        let mut candidate = self.read_answer(work, &answer, progress)?;
        answer.require_completed()?;
        self.remaining(ctx)?;

        let changes = workspace.changes()?;
        let checks = match review {
            // The last turn's checks ran on exactly this tree while the session was stopped.
            Some(review) if review.changes == changes => review.checks,
            _ => {
                progress.changes = Some(changes.clone());
                let before = workspace.tree()?;
                let run = self.run_checks(ctx, &workspace.path, &work.run.profile.checks).await?;
                if !workspace.keeps(&before)? {
                    return Err(failure(RuntimeError::InvalidInput));
                }
                run
            }
        };
        progress.changes = Some(changes.clone());
        self.after_run(ctx, workspace).await?;
        self.remaining(ctx)?;
        candidate.changes = Some(changes);
        candidate.checks = Some(candidates::candidate_checks(checks.results));
        Ok(self.result(candidate, answer.usage))
    }

    /// Prepares the candidate of any other kind without a workflow: one read-only invocation that must change nothing.
    async fn prepare_candidate(
        &self,
        ctx: &Ctx,
        work: &RuntimeWorkInput,
        workspace: &Workspace,
        progress: &mut Progress,
    ) -> Result<RuntimeWorkResult> {
        let (kind, verified) = (work.run.kind, self.verified_checks());
        let options = WorkOptions { verified_checks: verified.as_deref(), ..WorkOptions::default() };
        let (prompt, schema) = (work_prompt(work, &options)?, answers::candidate_schema(kind));
        let answer = self.invoke(ctx, &workspace.path, effort::of_stage(kind), prompt, &schema, true).await?;
        let candidate = self.read_answer(work, &answer, progress)?;
        answer.require_completed()?;
        self.remaining(ctx)?;
        if !workspace.changes()?.is_empty() {
            return Err(failure(RuntimeError::InvalidInput));
        }
        if kind == Stage::Ontology {
            self.validate_ontology(ctx, &workspace.path, &candidate).await?;
        }
        self.remaining(ctx)?;
        Ok(self.result(candidate, answer.usage))
    }

    /// Reads the candidate a model answered and completes it with what the runner knows; it counts as the round's from
    /// then on.
    fn read_answer(&self, work: &RuntimeWorkInput, answer: &Answer, progress: &mut Progress) -> Result<Candidate> {
        progress.usage.set(answer.usage.clone());
        let read = answers::parse(&answer.text).and_then(|mut value| {
            fixed_files::cite(&mut value, &work.snapshot.files);
            answers::read_candidate(value)
        });
        let mut candidate = read.map_err(|malformed| answer.unread(malformed))?;
        if candidate.kind != work.run.kind {
            return Err(failure(RuntimeError::InvalidInput));
        }
        self.complete(&mut candidate, &work.snapshot.files);
        progress.candidate = Some(candidate.clone());
        Ok(candidate)
    }

    /// Keeps the last rate limits a conversation reported for the round's result.
    pub fn keep_rate_limits(&mut self, conversation: &Conversation) {
        if conversation.rate_limits.is_some() {
            self.rate_limits.clone_from(&conversation.rate_limits);
        }
    }
}

/// Whether the candidate is a change that needs a contract outside the reviewed scope.
pub(crate) fn is_scope_changed(candidate: &Candidate) -> bool {
    candidate.kind == Stage::Change && candidate.scope_changed == Some(true)
}

/// The change a turn that asked for input leaves: it claims nothing, so the round goes on with the workspace as it is.
pub(crate) fn input_requested_change() -> Candidate {
    candidates::change(Vec::new(), Vec::new(), INPUT_REQUESTED_SUMMARY, false)
}

/// The summary of a round that a failed preparation step ended.
fn not_started(failed: &HookResult) -> String {
    let ended = if failed.status == HookStatus::TimedOut { "timed out" } else { "failed" };
    match failed.hook {
        Hook::InstallTools => format!("Installing the declared language tools {ended}; Codex did not start."),
        hook => format!("The {} workspace hook {ended}; Codex did not start.", hook.as_str()),
    }
}

/// What follows each turn of a build without a workflow.
struct Turns<'t, 'r> {
    round: &'t Round<'r>,
    work: &'t RuntimeWorkInput,
    workspace: &'t mut Workspace,
    changes: &'t mut Option<Vec<Change>>,
    /// The last turn whose registered checks ran; None when they did not run after the last one.
    review: Option<Review>,
}

/// The registered checks that ran after a turn while the session was stopped, and the changes they ran on.
struct Review {
    turn: i64,
    checks: CheckRun,
    changes: Vec<Change>,
}

#[async_trait::async_trait]
impl AfterTurn for Turns<'_, '_> {
    async fn after_turn(&mut self, ctx: &Ctx, turn: Turn) -> Result<Option<String>> {
        self.review = None;
        // Any other answer ends the session and is judged once it is gone.
        let answer = jsjson::parse(&turn.text).map_err(Into::into);
        let answer = answer.and_then(|answer| answers::read_candidate_of(Stage::Change, answer));
        let Ok(answer) = answer else { return Ok(None) };
        let (changes, before) = self.workspace.changes_and_tree()?;
        *self.changes = Some(changes.clone());
        let checks = self.round.run_checks(ctx, &self.workspace.path, &self.work.run.profile.checks).await?;
        if !self.workspace.keeps(&before)? {
            return Err(failure(RuntimeError::InvalidInput));
        }
        // What the checks left behind stays out of the candidate and of the next turn's change.
        self.workspace.rebase(before)?;
        let review = self.review.insert(Review { turn: turn.number, checks, changes });
        let checks = &review.checks;
        let done = turn.last || is_scope_changed(&answer) || candidates::all_passed(&checks.results);
        if done || self.round.is_over(ctx) {
            return Ok(None);
        }
        self.round.report(Phase::Modifying);
        checks.continuation(turn.number + 1).map(Some)
    }
}
