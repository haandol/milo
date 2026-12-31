//! The admission of the work each request waits for, and of the reviews signals ask for.

use std::collections::HashMap;

use base::Result;
use cstore::{
    Baseline, Evolution, Project, ProjectStatus, Review, ReviewKind, ReviewStatus, Run, RunKind, RunStatus,
    TaskKind, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, code_of, run_ended};
use loop_records::ReviewWork;
use records::{Entry, listed, required, stored};
use requests::{
    PassedTicketWork, ProjectRecords, outdated_analysis, parent_revision_replaced, passed_ticket_premises,
    passed_ticket_work, pending_redraft, record_refused_redraft, require_confirmation_of,
    require_meaning_reconfirmation, require_premise_confirmation, retried_review, review_retry_due,
    successor_revision,
};
use store::atomic;
use tickets::{milo_caused_review, needs_ticket_review, reopen_milo_caused_review};

use crate::control_loop::Loop;
use crate::understanding::named;

impl Loop {
    /// Admits the due work of every request: the analysis of a received one, the decision drafting of one that needs
    /// decisions without any, the redraft of a returned decision, once per return, and the code work of a ready one. Work
    /// that stopped and decisions that wait for review have the premises they rest on checked first.
    pub(crate) async fn admit_requests(&self, ctx: &Ctx) -> Result<()> {
        let mut admission = Admission { control: self, branches: HashMap::new(), preparing: HashMap::new() };
        for request in listed::<WorkRequest>(ctx, &*self.context.store, None).await? {
            Box::pin(admission.admit(ctx, &request)).await?;
        }
        Ok(())
    }

    /// Starts the review of each request iteration that a person's feedback or a pull request's outcome signalled; the
    /// completion of a review never does.
    pub(crate) async fn start_reviews(&self, ctx: &Ctx) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        for Entry { value: review, .. } in listed::<Review>(ctx, store, None).await? {
            let is_pending = review.status == ReviewStatus::Pending && review.kind == ReviewKind::Workflow;
            let Some(request_id) = named(&review.request_id).filter(|_| is_pending) else { continue };
            if named(&review.evidence.signal_digest).is_none() {
                continue;
            }
            let request = required::<WorkRequest>(ctx, store, request_id).await?.value;
            let Ok(user) = context.user(ctx, owner_of(&request)).await else { continue };
            // Missing authority, a stop condition or an exhausted budget leaves the review pending and visible.
            let evolutions = &self.services.evolutions;
            let _ = evolutions.request_review(ctx, &user.id, &review.project_id, &review.id, review.revision).await;
        }
        Ok(())
    }
}

/// Whose authority the request's work runs under.
fn owner_of(request: &WorkRequest) -> &str {
    request.assignee_id.as_deref().unwrap_or(&request.initiator_id)
}

/// One pass over the requests, with what it finds out once for all of them.
struct Admission<'a> {
    control: &'a Loop,
    /// The branch's version by project and owner; None after a failed observation, which confirms no premise.
    branches: HashMap<(String, String), Option<String>>,
    /// Whether each project's understanding is being prepared.
    preparing: HashMap<String, bool>,
}

/// A request and the runs of it that decide what it starts next.
struct Work<'a> {
    request: &'a Entry<WorkRequest>,
    owner: &'a str,
    /// The work the request's state asks for; None when it asks for none.
    kind: Option<TaskKind>,
    /// Whether Milo reviews its ticket, whose review its analysis is.
    is_ticket: bool,
    runs: &'a [&'a Run],
    /// Those of the runs that are the work its state asks for: while there are any, that work starts no more.
    started: Vec<&'a Run>,
}

/// What the check of a request's premises found.
enum Premises {
    /// The request went to its owner's confirmation.
    Moved,
    /// They all hold.
    Kept,
    /// The request's ticket passed its review, and this work follows the premises that changed.
    Ticket(PassedTicketWork),
}

impl Admission<'_> {
    /// Admits the request's due work, if any. What refuses it leaves the request visible as it is; a failure to read the
    /// work is an error.
    async fn admit(&mut self, ctx: &Ctx, request: &Entry<WorkRequest>) -> Result<()> {
        let control = self.control;
        let context = &*control.context;
        let store = &*context.store;
        let value = &request.value;
        let project = &required::<Project>(ctx, store, &value.project_id).await?.value;
        let Some(baseline_id) = named(&project.baseline_id).filter(|_| project.status == ProjectStatus::Active)
        else {
            return Ok(());
        };
        // A request held by its ticket's state, or whose ticket an event already showed outside the selection, starts
        // nothing until the ticket is back.
        if control.services.ticket_waits.waits_for_ticket(ctx, value).await? {
            return Ok(());
        }
        if self.withdraws_milo_caused_review(ctx, value).await? {
            return Ok(());
        }
        let kind = match value.state {
            WorkRequestState::Received => Some(TaskKind::Analysis),
            WorkRequestState::NeedsDecision if value.decision_ids.is_empty() => Some(TaskKind::Decision),
            WorkRequestState::Ready => Some(TaskKind::Change),
            _ => None,
        };
        let evolution_id = self.evolution_of(ctx, project, value).await?;
        let project_runs: Vec<Entry<Run>> = listed(ctx, store, Some(&project.id)).await?;
        let project_runs = project_runs.iter().map(|run| &run.value);
        let runs: Vec<&Run> = project_runs.filter(|run| run.request_id.as_ref() == Some(&value.id)).collect();
        let baseline = match kind {
            Some(TaskKind::Analysis) => stored::<Baseline>(ctx, store, baseline_id).await?,
            _ => None,
        };
        let baseline = baseline.as_ref().map(|baseline| &baseline.value);
        let is_ticket = needs_ticket_review(context, value);
        // A ticket's review that ended without a verdict and is tried again within the request's limits starts its next
        // attempt, and so does an analysis whose baseline was replaced under it.
        let is_started = |run: &&&Run| {
            kind.is_some_and(|kind| run.kind.as_str() == kind.as_str())
                && evolution_id.as_ref().is_none_or(|id| run.evolution_id.as_ref() == Some(id))
                && !outdated_analysis(run, Some(baseline_id), baseline)
                && !(is_ticket && retried_review(run))
        };
        let started = runs.iter().filter(is_started).copied().collect();
        let work = Work { request, owner: owner_of(value), kind, is_ticket, runs: &runs, started };
        let Some(task) = self.next_task(ctx, &work).await? else { return Ok(()) };
        if !self.waits(ctx, &work, task).await? {
            self.start(ctx, &work, task).await;
        }
        Ok(())
    }

    /// Withdraws the review of a ticket request whose failed review asks its requester nothing, only what Milo itself had
    /// to make ready or confirm: that is no verdict of the requester's, so the content of the latest revision waits for its
    /// review again, without an edit. Answers whether the request's review is such a one; it then starts nothing in this
    /// pass.
    async fn withdraws_milo_caused_review(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool> {
        let context = &*self.control.context;
        let store = &*context.store;
        if request.state != WorkRequestState::NeedsClarification || !needs_ticket_review(context, request) {
            return Ok(false);
        }
        if milo_caused_review(ctx, context, request).await?.is_none() {
            return Ok(false);
        }
        if successor_revision(ctx, store, request).await?.is_none() {
            // A refused or conflicting write is tried again at a later pass.
            let _ = atomic(store, ctx, |ctx| async move {
                context.check_control(&ctx).await?;
                reopen_milo_caused_review(&ctx, context, request).await
            })
            .await;
        }
        Ok(true)
    }

    /// The project's evolution while the request is the work it evolves: only that evolution's runs count as started.
    async fn evolution_of(&self, ctx: &Ctx, project: &Project, request: &WorkRequest) -> Result<Option<String>> {
        let store = &*self.control.context.store;
        let Some(id) = named(&project.evolution_id) else { return Ok(None) };
        let Some(evolution) = stored::<Evolution>(ctx, store, id).await? else { return Ok(None) };
        let Some(request_id) = named(&evolution.value.request_id) else { return Ok(None) };
        let evolved = required::<WorkRequest>(ctx, store, request_id).await?.value;
        Ok((evolved.logical_key == request.logical_key).then_some(evolution.value.id))
    }

    /// The work the request starts next as its state and its premises stand; None when it starts none now.
    ///
    /// A ready request whose code work stopped without delivering, with or without changes, and a request whose decisions
    /// wait for review are checked against their analysis premises and the adopted meaning first, so a replaced revision,
    /// moved source, renewed baseline, switched ontology, changed adopted meaning or stale decision basis becomes visible
    /// confirmation instead of a silently refused retry, resume, publication or approval. Work that is executing or
    /// delivered its result keeps the request.
    ///
    /// A ticket request whose content passed its review, including one waiting for its decisions to be drafted, is not
    /// reviewed again: a changed premise other than a newer revision analyses it again with its review fixed, and then
    /// drafts the decisions that analysis changed again (see [`PassedTicketWork`]).
    async fn next_task(&mut self, ctx: &Ctx, work: &Work<'_>) -> Result<Option<TaskKind>> {
        let Entry { value: request, .. } = work.request;
        let is_reviewing = request.state == WorkRequestState::NeedsDecision
            && !request.decision_ids.is_empty()
            && work.runs.iter().all(|run| run_ended(run.status));
        let is_drafting = work.kind == Some(TaskKind::Decision) && work.is_ticket && work.started.is_empty();
        let is_stopped = work.kind == Some(TaskKind::Change) && work.started.iter().all(|run| has_stopped(run));
        let mut task = work.kind;
        if is_drafting || is_stopped || is_reviewing {
            let Some(branch_sha) = self.branch(ctx, &request.project_id, work.owner).await else {
                return Ok(None);
            };
            match self.check_premises(ctx, work, &branch_sha).await {
                // A check that failed is made again at a later pass.
                Err(_) | Ok(Premises::Moved) => return Ok(None),
                Ok(Premises::Ticket(next)) if follows_premises(work.runs, next) => return Ok(None),
                Ok(Premises::Ticket(next)) => task = Some(task_of(next)),
                Ok(Premises::Kept) if is_reviewing => {
                    let store = &*self.control.context.store;
                    if pending_redraft(ctx, store, request, work.runs).await?.is_some() {
                        task = Some(TaskKind::Decision);
                    }
                }
                Ok(Premises::Kept) => {}
            }
        }
        Ok(task.filter(|_| task != work.kind || work.started.is_empty()))
    }

    /// The project's branch version as the owner sees it.
    async fn branch(&mut self, ctx: &Ctx, project_id: &str, owner: &str) -> Option<String> {
        let key = (project_id.to_owned(), owner.to_owned());
        if let Some(observed) = self.branches.get(&key) {
            return observed.clone();
        }
        let context = &*self.control.context;
        let observed = match context.user(ctx, owner).await {
            Ok(user) => context.current_source(ctx, &user.id, project_id).await.ok(),
            Err(_) => None,
        };
        let branch_sha = observed.map(|source| source.branch_sha);
        self.branches.insert(key, branch_sha.clone());
        branch_sha
    }

    /// Checks, in one transaction under the lease, the request's premises against the adopted meaning and the branch's
    /// version, and sends a request whose premises changed to its owner's confirmation unless work follows them. A passed
    /// ticket's premises are found once: the confirmation takes them while the request is still the revision they were
    /// found for.
    async fn check_premises(&self, ctx: &Ctx, work: &Work<'_>, branch_sha: &str) -> Result<Premises> {
        let context = &*self.control.context;
        let tickets = &self.control.ticket_reviews;
        let (request, owner) = (work.request, work.owner);
        let checked = atomic(&*context.store, ctx, |ctx| async move {
            context.check_control(&ctx).await?;
            if self.reconfirms_meaning(&ctx, &request.value, owner).await? {
                return Ok(Premises::Moved);
            }
            let is_moved = match passed_ticket_premises(&ctx, context, tickets, request, branch_sha).await? {
                Some(changed) => match passed_ticket_work(&changed) {
                    Some(next) => return Ok(Premises::Ticket(next)),
                    None => require_confirmation_of(&ctx, context, &request.value, owner, &changed).await?,
                },
                None => {
                    let observed = &request.value;
                    require_premise_confirmation(&ctx, context, tickets, observed, owner, branch_sha).await?
                }
            };
            Ok(if is_moved { Premises::Moved } else { Premises::Kept })
        });
        checked.await
    }

    /// Sends the request to confirmation when it rests on meaning the adopted model now states differently, and answers
    /// whether it did. Runs in the caller's transaction.
    async fn reconfirms_meaning(&self, ctx: &Ctx, request: &WorkRequest, owner: &str) -> Result<bool> {
        let context = &*self.control.context;
        let approvals = &*self.control.services.approvals;
        let tickets = &self.control.ticket_reviews;
        let only = std::slice::from_ref(&request.id);
        let project_id = &request.project_id;
        let moved =
            require_meaning_reconfirmation(ctx, context, tickets, approvals, project_id, owner, Some(only)).await?;
        Ok(!moved.is_empty())
    }

    /// Whether the work does not start in this pass.
    async fn waits(&mut self, ctx: &Ctx, work: &Work<'_>, task: TaskKind) -> Result<bool> {
        let context = &*self.control.context;
        let store = &*context.store;
        let request = &work.request.value;
        // A replaced input revision starts no further work; its newer revision is analysed instead. A subtask of a replaced
        // parent revision waits until the newer parent revision's analysis settles it.
        if successor_revision(ctx, store, request).await?.is_some()
            || parent_revision_replaced(ctx, store, request).await?
        {
            return Ok(true);
        }
        match task {
            // A subtask's code work waits until every subtask it depends on merged or ended without a change.
            TaskKind::Change if request.depends_on.as_ref().is_some_and(|ids| !ids.is_empty()) => {
                let records = ProjectRecords::read(ctx, store, &request.project_id).await?;
                Ok(!records.work().unfinished_dependencies(request).is_empty())
            }
            TaskKind::Analysis => {
                let retry_due = review_retry_due(work.runs.iter().copied()).filter(|_| work.is_ticket);
                Ok(retry_due.is_some_and(|due| (context.now() as f64) < due)
                    || self.is_preparing(ctx, &request.project_id).await)
            }
            // Work resting on meaning the adopted model now states differently moves to visible confirmation instead of
            // being retried against a gate it can no longer pass.
            TaskKind::Decision => {
                let admission = &*self;
                let moved = atomic(store, ctx, |ctx| async move {
                    context.check_control(&ctx).await?;
                    admission.reconfirms_meaning(&ctx, request, work.owner).await
                });
                Ok(moved.await.unwrap_or(true))
            }
            _ => Ok(false),
        }
    }

    /// Whether the project's understanding is being prepared. A preparation that cannot run holds nothing: the analysis
    /// reports the missing or outdated model as needing confirmation.
    async fn is_preparing(&mut self, ctx: &Ctx, project_id: &str) -> bool {
        if let Some(is_preparing) = self.preparing.get(project_id) {
            return *is_preparing;
        }
        let is_preparing = self.control.prepares_understanding(ctx, project_id).await.unwrap_or(false);
        self.preparing.insert(project_id.to_owned(), is_preparing);
        is_preparing
    }

    /// Queues the work under the owner's authority. Missing authority or prerequisites leave the request visible for
    /// review; a redraft the request's limits refuse is recorded on it, so no later pass tries it again.
    async fn start(&self, ctx: &Ctx, work: &Work<'_>, task: TaskKind) {
        let context = &*self.control.context;
        let WorkRequest { id, project_id, .. } = &work.request.value;
        let Ok(user) = context.user(ctx, work.owner).await else { return };
        let runs = &self.control.services.runs;
        let queued = runs.enqueue(ctx, &user.id, project_id, task, Some(id), ReviewWork::default()).await;
        let is_exhausted = queued.is_err_and(|error| code_of(&error) == Code::BudgetExhausted);
        if is_exhausted && task == TaskKind::Decision {
            // A refused or conflicting write is tried again at a later pass, as the redraft then is.
            let _ = atomic(&*context.store, ctx, |ctx| async move {
                context.check_control(&ctx).await?;
                record_refused_redraft(&ctx, context, id).await
            })
            .await;
        }
    }
}

/// Whether the code work stopped without delivering: it failed, was cancelled, waits for a person or holds a publication
/// that met a conflict.
fn has_stopped(run: &Run) -> bool {
    let is_conflicting = run.status == RunStatus::AwaitingExternal
        && run.stage == "publication_waiting"
        && run.reason.as_deref() == Some(Code::Conflict.as_str());
    let is_over = matches!(run.status, RunStatus::Failed | RunStatus::Cancelled | RunStatus::AwaitingUser);
    run.result_id.is_none() && (is_over || is_conflicting)
}

fn task_of(work: PassedTicketWork) -> TaskKind {
    match work {
        PassedTicketWork::Analysis => TaskKind::Analysis,
        PassedTicketWork::Decision => TaskKind::Decision,
    }
}

/// Whether the work that follows a passed ticket's changed premises was already started for the analysis the request
/// holds. It is started once per analysis: one since then that runs, or ended without being tried again, as on a template
/// error, starts no other, and neither does a decision drafting since.
fn follows_premises(runs: &[&Run], work: PassedTicketWork) -> bool {
    let is_held = |run: &&&Run| run.kind == RunKind::Analysis && run.status == RunStatus::Completed;
    let analysed = runs.iter().filter(is_held).map(|run| run.created_at).fold(f64::NEG_INFINITY, f64::max);
    runs.iter().filter(|run| run.created_at > analysed).any(|run| match work {
        PassedTicketWork::Analysis => run.kind == RunKind::Analysis && !retried_review(run),
        PassedTicketWork::Decision => run.kind == RunKind::Decision,
    })
}
