//! The claim of queued work: which of it takes the installation's free places, in which order, and what a claim fixes.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use cstore::{Project, ProjectStatus, Run, RunKind, RunStatus, TicketSnapshot, WorkRequest};
use ctx::Ctx;
use domain::{Code, FACTORY_TURNS, code_of, normalize_name, run_ended};
use factory::EffectiveOperations;
use jsjson::{Value, obj};
use platform::{DAILY_TOKEN_WINDOW_MS, LogKeys};
use ports::ConductorPort;
use projects::{factory_loop_operations, project_operations};
use records::{Entry, stored};
use rules::budget::{run_budget, window_tokens};
use store::atomic;
use tickets::{ClaimPick, waits_for_ticket};
use work_domain::runs::{QueuedWork, claim_order, concurrency_capped, is_factory_loop_run};

use crate::support::{ExecutionStep, named, new_conductor, occupies_slot};
use crate::{Runs, values};

/// How a dispatcher's claim takes queued work that would take a free place now.
#[async_trait]
pub trait ClaimPicks: Send {
    async fn pick(&mut self, ctx: &Ctx, run: &Run) -> Result<ClaimPick>;
}

/// The tickets feature's, whose tracker read sessions judge the picks.
#[async_trait]
impl ClaimPicks for tickets::Claims {
    async fn pick(&mut self, ctx: &Ctx, run: &Run) -> Result<ClaimPick> {
        tickets::Claims::pick(self, ctx, run).await
    }
}

/// Who takes over the work a claim starts.
#[derive(Clone, Copy)]
pub(crate) enum Claimant<'a> {
    /// This process executes it.
    Process,
    /// A new conductor, which the claim records and then starts, advances it step by step.
    NewConductor(&'a dyn ConductorPort),
    /// The conductor of this retry claims it again. The retry is ordered among the rest of the waiting work, which it never
    /// overtakes, and nothing else is claimed.
    OwnConductor(&'a Entry<Run>),
}

/// Why queued work cannot start now, as far as the work itself shows.
enum Held {
    /// This process runs it, or its infrastructure retry is not due yet.
    Waiting,
    /// Its cancellation is recorded or its project is not active: a claim ends it then.
    Cancelled,
}

/// Whether a reader may answer what this pass read before.
#[derive(Clone, Copy, PartialEq)]
enum Reading {
    Earlier,
    /// Read again, as the claim's own transaction must.
    Fresh,
}

impl Runs {
    /// Claims queued work in admission order while the installation has a free place (see [`tick`](Runs::tick)), and answers
    /// whether it claimed any. Work that already has its own conductor is left to it, but for the retry its conductor claims
    /// again.
    ///
    /// With `picks`, work that would take a free place now — its holds, its repository's writer, its project's limits and
    /// what the claim's own transaction refuses judged first — is claimed as they answer: at once, or it keeps that place
    /// unchanged while its ticket is read, so no work after it in the order takes the place meanwhile, or it keeps none.
    pub(crate) async fn claim_queued(
        &self,
        ctx: &Ctx,
        claimant: Claimant<'_>,
        mut picks: Option<&mut dyn ClaimPicks>,
    ) -> Result<bool> {
        let mut has_claimed = false;
        let all = self.listed_runs(ctx, None).await?;
        let Some(mut pass) = ClaimPass::open(ctx, self, &all).await? else { return Ok(false) };
        for queued in pass.waiting(ctx, &all, claimant).await? {
            if self.is_stopping() || pass.available == 0 {
                break;
            }
            if let Claimant::OwnConductor(retry) = claimant
                && queued.value.id != retry.value.id
            {
                // Work ahead of the retry that could start goes first; the retry then waits for the ordinary claim.
                if self.held(ctx, &queued.value).await?.is_none() && pass.has_place(ctx, &queued.value).await? {
                    break;
                }
                continue;
            }
            match self.held(ctx, &queued.value).await? {
                Some(Held::Waiting) => continue,
                Some(Held::Cancelled) => {
                    self.cancel_queued(ctx, &queued.value.id).await?;
                    continue;
                }
                None => {}
            }
            if !pass.has_place(ctx, &queued.value).await? {
                continue;
            }
            if let Some(picks) = picks.as_deref_mut() {
                // Work the claim's own transaction would refuse takes no place either.
                if pass.must_wait(ctx, &queued.value).await? {
                    continue;
                }
                match picks.pick(ctx, &queued.value).await? {
                    ClaimPick::Claim => {}
                    // Work whose connection's read failed keeps no place: the work after it takes it.
                    ClaimPick::Skip => continue,
                    // Work whose ticket is being read keeps its place, unchanged; no work after it takes it meanwhile.
                    ClaimPick::Wait => {
                        pass.take_place(ctx, queued.clone()).await?;
                        continue;
                    }
                }
            }
            if let Err(refusal) = self.check_admission(ctx, queued, false).await {
                self.refuse_queued(ctx, &queued.value.id, &refusal).await?;
                continue;
            }
            let Some(claimed) = pass.reads.claim(ctx, &queued.value.id, claimant).await? else { continue };
            pass.reads.log_dispatched(ctx, &claimed.value).await?;
            has_claimed = true;
            match claimant {
                Claimant::Process => self.spawn(&claimed.value.id, ExecutionStep::default()),
                Claimant::OwnConductor(_) => {}
                Claimant::NewConductor(conductors) => {
                    if let Some(conductor) = claimed.value.conductor.get() {
                        self.start_conductor(ctx, conductors, &claimed.value.id, &conductor.id).await?;
                    }
                }
            }
            pass.take_place(ctx, claimed).await?;
        }
        Ok(has_claimed)
    }

    /// The one judgement every claim and its candidates share of queued work itself; None when nothing of it holds the work.
    /// Its ticket, a limit and a writer of its repository are judged by the claim itself.
    async fn held(&self, ctx: &Ctx, run: &Run) -> Result<Option<Held>> {
        if self.running_work(&run.id).is_some() {
            return Ok(Some(Held::Waiting));
        }
        if run.cancel_requested {
            return Ok(Some(Held::Cancelled));
        }
        let project = stored::<Project>(ctx, &*self.context.store, &run.project_id).await?;
        if !project.is_some_and(|project| project.value.status == ProjectStatus::Active) {
            return Ok(Some(Held::Cancelled));
        }
        Ok(self.is_retry_ahead(run).then_some(Held::Waiting))
    }

    /// Whether the work waits for an infrastructure retry that is not due yet.
    fn is_retry_ahead(&self, run: &Run) -> bool {
        run.retry.get().is_some_and(|retry| retry.due_at > self.now())
    }

    async fn cancel_queued(&self, ctx: &Ctx, run_id: &str) -> Result<()> {
        self.end_queued(ctx, run_id, |current| {
            current
                .object()
                .clone()
                .with("status", RunStatus::Cancelled.as_str())
                .with("stage", "cancelled")
                .with("cancelRequested", true)
        })
        .await
    }

    /// Ends work that failed its admission check with that reason, without starting it.
    async fn refuse_queued(&self, ctx: &Ctx, run_id: &str, refusal: &Error) -> Result<()> {
        let code = code_of(refusal);
        let status = if code == Code::Cancelled { RunStatus::Cancelled } else { RunStatus::Failed };
        self.end_queued(ctx, run_id, |current| {
            let mut next = current.object().clone();
            next.set("status", status.as_str()).set("stage", code.as_str()).set("reason", code.as_str());
            if current.value.retry.get().is_some() {
                next.set("retry", Value::Null);
            }
            next
        })
        .await
    }

    /// Records the end of queued work, counted unless an earlier write already ended it.
    async fn end_queued(
        &self,
        ctx: &Ctx,
        run_id: &str,
        end: impl Fn(&Entry<Run>) -> jsjson::Object + Send + Sync,
    ) -> Result<()> {
        let end = &end;
        let transaction = atomic(&*self.context.store, ctx, |ctx| async move {
            let current = self.required_run(&ctx, run_id).await?;
            let ended = end(&current).with("updatedAt", self.now());
            let ended = self.put_run(&ctx, ended, current.value.revision).await?;
            Ok((!run_ended(current.value.status)).then_some(ended))
        });
        let ended = transaction.await?;
        self.observe_ends(ended.as_slice());
        Ok(())
    }

    /// Whether the installation's runs recorded its daily token cap within the window: nothing new starts then — no queued
    /// work, no due retry — and the work already running goes on; the first pass below the cap claims again.
    pub(crate) fn reaches_daily_tokens(&self, all: &[Entry<Run>]) -> bool {
        window_tokens(values(all), self.now(), DAILY_TOKEN_WINDOW_MS as f64) >= self.context.daily_token_limit
    }
}

/// One pass over the queued work.
struct ClaimPass<'a> {
    reads: ClaimReads<'a>,
    /// The work that holds a place, that of this pass included.
    started: Vec<Entry<Run>>,
    /// The write reservations held (see [`ClaimReads::writer`]).
    writing: HashSet<String>,
    /// The free places left.
    available: usize,
}

impl<'a> ClaimPass<'a> {
    /// None when nothing new may start.
    async fn open(ctx: &Ctx, runs: &'a Runs, all: &[Entry<Run>]) -> Result<Option<ClaimPass<'a>>> {
        let started: Vec<Entry<Run>> = all.iter().filter(|run| occupies_slot(&run.value)).cloned().collect();
        let available = runs.context.concurrency.saturating_sub(started.len());
        if available == 0 || runs.reaches_daily_tokens(all) {
            return Ok(None);
        }
        let mut pass =
            ClaimPass { reads: ClaimReads::new(runs), started: Vec::new(), writing: HashSet::new(), available };
        for run in &started {
            pass.reserve_write(ctx, &run.value).await?;
        }
        pass.started = started;
        Ok(Some(pass))
    }

    fn placed(&self) -> Vec<&Run> {
        values(&self.started).collect()
    }

    /// The queued work this pass may claim, in the order the claim takes it.
    async fn waiting<'r>(
        &self,
        ctx: &Ctx,
        all: &'r [Entry<Run>],
        claimant: Claimant<'_>,
    ) -> Result<Vec<&'r Entry<Run>>> {
        let own = match claimant {
            Claimant::OwnConductor(retry) => retry.value.conductor.get().map(|conductor| &conductor.id),
            _ => None,
        };
        let mut queue: Vec<(&Entry<Run>, Option<TicketSnapshot>)> = Vec::new();
        for run in all.iter().filter(|run| run.value.status == RunStatus::Queued) {
            // Work with a conductor of its own is advanced by that conductor, waiting for a retry or a session.
            let conductor = run.value.conductor.get().map(|conductor| &conductor.id);
            if conductor.is_some() && conductor != own {
                continue;
            }
            let request = self.reads.request_of(ctx, &run.value, Reading::Earlier).await?;
            queue.push((run, request.and_then(|request| request.ticket.get().cloned())));
        }
        js::stable_sort(&mut queue, |(run, ticket), (other, others)| {
            let work = QueuedWork { run: &run.value, ticket: ticket.as_ref() };
            claim_order(work, QueuedWork { run: &other.value, ticket: others.as_ref() }).is_lt()
        });
        Ok(queue.into_iter().map(|(run, _)| run).collect())
    }

    /// Whether the waiting work could start beside the work that holds a place, judged without changing it: its request is not
    /// held, no other work of the same logical change writes, and its project's limits leave a place.
    async fn has_place(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        if self.reads.waits(ctx, run, Reading::Earlier).await? {
            return Ok(false);
        }
        if run.kind == RunKind::Change && self.writing.contains(&self.reads.writer(ctx, run).await?) {
            return Ok(false);
        }
        Ok(!self.reads.is_capped(ctx, run, &self.placed(), Reading::Earlier).await?)
    }

    /// Whether the claim's transaction would leave the work waiting beside the work that holds a place.
    async fn must_wait(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        Ok(self.reads.waits_for_model(ctx, run).await? || shares_allowance(&self.placed(), run))
    }

    /// Gives the work one of the free places.
    async fn take_place(&mut self, ctx: &Ctx, run: Entry<Run>) -> Result<()> {
        self.reserve_write(ctx, &run.value).await?;
        self.started.push(run);
        self.available -= 1;
        Ok(())
    }

    async fn reserve_write(&mut self, ctx: &Ctx, run: &Run) -> Result<()> {
        if run.kind == RunKind::Change {
            self.writing.insert(self.reads.writer(ctx, run).await?);
        }
        Ok(())
    }
}

/// Whether other work shares the run's allowance: never two executions of one allowance at once.
fn shares_allowance(others: &[&Run], run: &Run) -> bool {
    let id = run_budget(run).id;
    others.iter().any(|other| other.project_id == run.project_id && run_budget(other).id == id)
}

/// What a pass reads once: requests, repositories and operational settings. The claim's own transaction reads the requests
/// again.
struct ClaimReads<'a> {
    runs: &'a Runs,
    /// A project's repository never changes.
    repositories: Mutex<HashMap<String, String>>,
    requests: Mutex<HashMap<String, Option<Arc<WorkRequest>>>>,
    operations: Mutex<HashMap<String, EffectiveOperations>>,
}

fn held<T: Clone>(cache: &Mutex<HashMap<String, T>>, key: &str) -> Option<T> {
    cache.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned()
}

fn hold<T: Clone>(cache: &Mutex<HashMap<String, T>>, key: &str, value: T) -> T {
    cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned(), value.clone());
    value
}

impl<'a> ClaimReads<'a> {
    fn new(runs: &'a Runs) -> ClaimReads<'a> {
        ClaimReads {
            runs,
            repositories: Mutex::default(),
            requests: Mutex::default(),
            operations: Mutex::default(),
        }
    }

    /// The write reservation of a change: one writer per logical change of a repository. Other changes work on their own
    /// branches at once.
    async fn writer(&self, ctx: &Ctx, run: &Run) -> Result<String> {
        let repository = match held(&self.repositories, &run.project_id) {
            Some(repository) => repository,
            None => {
                let store = &*self.runs.context.store;
                let project = records::required::<Project>(ctx, store, &run.project_id).await?;
                hold(&self.repositories, &run.project_id, project.value.connection.repository_id)
            }
        };
        Ok(format!("{repository}:{}", run.logical_key))
    }

    async fn request_of(&self, ctx: &Ctx, run: &Run, reading: Reading) -> Result<Option<Arc<WorkRequest>>> {
        let Some(id) = named(&run.request_id) else { return Ok(None) };
        if reading == Reading::Earlier
            && let Some(request) = held(&self.requests, id)
        {
            return Ok(request);
        }
        let request = stored::<WorkRequest>(ctx, &*self.runs.context.store, id).await?;
        Ok(hold(&self.requests, id, request.map(|request| Arc::new(request.value))))
    }

    /// Whether the run's request is held, or its recorded ticket is outside the selection.
    async fn waits(&self, ctx: &Ctx, run: &Run, reading: Reading) -> Result<bool> {
        match self.request_of(ctx, run, reading).await? {
            Some(request) => waits_for_ticket(ctx, &*self.runs.context.store, &request).await,
            None => Ok(false),
        }
    }

    /// Whether the work is an analysis that waits, without failing, for its baseline's model re-evaluation.
    async fn waits_for_model(&self, ctx: &Ctx, run: &Run) -> Result<bool> {
        Ok(run.kind == RunKind::Analysis && self.runs.waits_for_reevaluation(ctx, run).await?)
    }

    async fn operations_of(&self, ctx: &Ctx, project_id: &str) -> Result<EffectiveOperations> {
        if let Some(settings) = held(&self.operations, project_id) {
            return Ok(settings);
        }
        let settings = project_operations(ctx, &self.runs.context, project_id).await?;
        Ok(hold(&self.operations, project_id, settings))
    }

    /// The current state of the run's ticket, normalized.
    async fn ticket_state(&self, ctx: &Ctx, run: &Run, reading: Reading) -> Result<Option<String>> {
        let request = self.request_of(ctx, run, reading).await?;
        let ticket = request.as_ref().and_then(|request| request.ticket.get());
        Ok(ticket.and_then(|ticket| named(&ticket.state)).map(normalize_name))
    }

    /// Whether the project's operational settings leave no place for the run among live work: its own concurrency, or the
    /// limit of its ticket's current state, counted by the state of each running ticket.
    async fn is_capped(&self, ctx: &Ctx, run: &Run, live: &[&Run], reading: Reading) -> Result<bool> {
        let settings = self.operations_of(ctx, &run.project_id).await?;
        // The states the limit may ask about, read only when the project limits work by ticket state.
        let mut states: HashMap<&str, Option<String>> = HashMap::new();
        if !settings.max_concurrent_by_state.is_empty() {
            let others = live.iter().copied().filter(|other| other.project_id == run.project_id);
            for asked in std::iter::once(run).chain(others) {
                states.insert(&asked.id, self.ticket_state(ctx, asked, reading).await?);
            }
        }
        Ok(concurrency_capped(
            run,
            live.iter().copied(),
            settings.max_concurrent,
            &settings.max_concurrent_by_state,
            |asked| states.get(&*asked.id)?.as_deref(),
        ))
    }

    /// Claims the queued work in one transaction that judges it again on what is stored now; None when it has to wait.
    async fn claim(&self, ctx: &Ctx, run_id: &str, claimant: Claimant<'_>) -> Result<Option<Entry<Run>>> {
        let runs = self.runs;
        let transaction = atomic(&*runs.context.store, ctx, |ctx| async move {
            let run = runs.required_run(&ctx, run_id).await?;
            let all = runs.listed_runs(&ctx, None).await?;
            let live: Vec<&Run> = values(&all).filter(|other| occupies_slot(other)).collect();
            let is_free = live.len() < runs.context.concurrency;
            if run.value.status != RunStatus::Queued || !is_free || runs.is_retry_ahead(&run.value) {
                return Ok(None);
            }
            if self.waits(&ctx, &run.value, Reading::Fresh).await?
                || self.is_capped(&ctx, &run.value, &live, Reading::Fresh).await?
                || self.waits_for_model(&ctx, &run.value).await?
                || shares_allowance(&live, &run.value)
                || self.is_written(&ctx, &run.value, &live).await?
            {
                return Ok(None);
            }
            self.start(&ctx, &run, claimant).await.map(Some)
        });
        transaction.await
    }

    /// Whether live work holds the write reservation of the run's change.
    async fn is_written(&self, ctx: &Ctx, run: &Run, live: &[&Run]) -> Result<bool> {
        if run.kind != RunKind::Change {
            return Ok(false);
        }
        let own = self.writer(ctx, run).await?;
        for other in live.iter().filter(|other| other.kind == RunKind::Change) {
            if self.writer(ctx, other).await? == own {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Records the claimed work as running. The operational settings and the turn limit in effect now are fixed for the run's
    /// executions: the factory loop definition's Codex time limits for the factory loop's work.
    async fn start(&self, ctx: &Ctx, run: &Entry<Run>, claimant: Claimant<'_>) -> Result<Entry<Run>> {
        let runs = self.runs;
        let settings = if is_factory_loop_run(&run.value) {
            factory_loop_operations(ctx, &runs.context, &run.value.project_id).await?
        } else {
            self.operations_of(ctx, &run.value.project_id).await?
        };
        let now = runs.now();
        let recorded = run.object().member("execution");
        let execution = if recorded.is_nullish() {
            let agent = run.value.profile.factory.as_ref().and_then(|factory| factory.agent.as_ref());
            let max_turns = agent.and_then(|agent| agent.max_turns).unwrap_or(FACTORY_TURNS.default as f64);
            obj! {
                "stallMs" => settings.stall_ms,
                "readTimeoutMs" => settings.read_timeout_ms,
                "maxTurns" => max_turns,
            }
            .into()
        } else {
            recorded.clone()
        };
        let mut next = run
            .object()
            .clone()
            .with("status", RunStatus::Running.as_str())
            .with("stage", "preparing")
            .with("activeSince", now)
            .with("execution", execution);
        if matches!(claimant, Claimant::NewConductor(_)) {
            next.set("conductor", new_conductor(now)?);
        }
        // A new claim starts its own executions; an earlier claim's is never followed again.
        runs.put_run(ctx, next.with("workId", Value::Null).with("updatedAt", now), run.value.revision).await
    }

    async fn log_dispatched(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let request = self.request_of(ctx, run, Reading::Earlier).await?;
        let ticket = request.as_ref().and_then(|request| request.ticket.get());
        self.runs.context.log(
            "run.dispatched",
            LogKeys {
                project_id: Some(&run.project_id),
                request_id: run.request_id.as_deref(),
                run_id: Some(&run.id),
                ticket: ticket.and_then(|ticket| ticket.identifier.as_deref()),
                failures: run.retry.get().map(|retry| retry.failures),
                ..LogKeys::default()
            },
        );
        Ok(())
    }
}
