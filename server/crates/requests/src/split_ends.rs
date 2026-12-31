//! Ending split parents and stopping subtasks.

use std::collections::HashSet;

use base::Result;
use cstore::{Project, Run, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::run_ended;
use jsjson::{Object, Value};
use platform::Context;
use records::{Entry, listed, put, required};
use rules::budget;
use store::atomic;

use crate::premises::confirm_changed_premises;
use crate::project_work::{ProjectRecords, ProjectWork, is_ended};
use crate::revisions::{PARENT_REVISED, replaced_revisions, split_parent_id};

/// The run's record with a cancellation request recorded at `now` that is not the request's hold (see
/// [`budget::cancellation_requested`]), updated now.
pub fn cancellation_requested(run: &Entry<Run>, now: i64) -> Object {
    budget::cancellation_requested(run.object().clone(), &run.value, now as f64, false).with("updatedAt", now)
}

/// Records stop intent on those of the runs that belong to one of the requests and have not ended, so queued work is
/// never claimed, and answers them as they were. Runs in the caller's transaction.
pub(crate) async fn stop_runs<'a>(
    ctx: &Ctx,
    context: &Context,
    runs: &'a [Entry<Run>],
    request_ids: &HashSet<&str>,
) -> Result<Vec<&'a Entry<Run>>> {
    let mut stopped = Vec::new();
    for run in runs {
        let is_theirs = run.value.request_id.as_deref().is_some_and(|id| request_ids.contains(id));
        if is_theirs && !run_ended(run.value.status) {
            let record = cancellation_requested(run, context.now());
            put::<Run>(ctx, &*context.store, record, run.value.revision).await?;
            stopped.push(run);
        }
    }
    Ok(stopped)
}

/// The [`stop_runs`] of the request's runs as stored now.
pub(crate) async fn stop_open_runs(ctx: &Ctx, context: &Context, request: &WorkRequest) -> Result<()> {
    let runs: Vec<Entry<Run>> = listed(ctx, &*context.store, Some(&request.project_id)).await?;
    stop_runs(ctx, context, &runs, &HashSet::from([request.id.as_str()])).await?;
    Ok(())
}

/// Moves the request to the state, in the caller's transaction.
async fn end(ctx: &Ctx, context: &Context, request: &Entry<WorkRequest>, state: WorkRequestState) -> Result<()> {
    let record = request.object().clone().with("state", state.as_str()).with("updatedAt", context.now());
    put::<WorkRequest>(ctx, &*context.store, record, request.value.revision).await?;
    Ok(())
}

/// The subtasks split from any of the parent revisions, every revision of each.
pub fn split_from<'a>(parents: &[&WorkRequest], requests: &'a [Entry<WorkRequest>]) -> Vec<&'a Entry<WorkRequest>> {
    let ids: HashSet<&str> = parents.iter().map(|parent| parent.id.as_str()).collect();
    let is_theirs =
        |request: &&Entry<WorkRequest>| split_parent_id(&request.value).is_some_and(|id| ids.contains(id));
    requests.iter().filter(is_theirs).collect()
}

/// What [`end_split_from`] ended.
#[derive(Clone, Debug, Default)]
pub struct EndedSplit {
    /// The ended subtasks, as they were before.
    pub subtasks: Vec<Entry<WorkRequest>>,
    /// The runs that were executing or parked for a session, which the caller interrupts.
    pub interrupted_run_ids: Vec<String>,
}

/// Ends the subtasks split from the parents together with the ticket those came from: each subtask that has not ended
/// (merged, ended without a change or cancelled) is cancelled, started or not, and its unfinished runs receive stop
/// intent. A subtask that ended keeps the runs about its ended work. Runs in the caller's transaction.
pub async fn end_split_from(
    ctx: &Ctx,
    context: &Context,
    project_id: &str,
    parents: &[&WorkRequest],
) -> Result<EndedSplit> {
    let records = ProjectRecords::read(ctx, &*context.store, project_id).await?;
    let work = records.work();
    let mut subtasks = split_from(parents, &records.requests);
    subtasks.retain(|subtask| !work.is_finished(&subtask.value));
    for subtask in &subtasks {
        end(ctx, context, subtask, WorkRequestState::Cancelled).await?;
    }
    let ids = subtasks.iter().map(|subtask| subtask.value.id.as_str()).collect();
    let stopped = stop_runs(ctx, context, &records.runs, &ids).await?;
    let interrupted = stopped
        .into_iter()
        .filter(|run| run.value.status == RunStatus::Running || run.value.stage == "worker_waiting");
    Ok(EndedSplit {
        interrupted_run_ids: interrupted.map(|run| run.value.id.clone()).collect(),
        subtasks: subtasks.into_iter().cloned().collect(),
    })
}

/// Stops a subtask whose code work has not started: it is cancelled and its unfinished runs receive stop intent.
/// Nothing changes once it ended or its code work started meanwhile. Runs in the caller's transaction.
pub(crate) async fn stop_unstarted(ctx: &Ctx, context: &Context, id: &str) -> Result<()> {
    let current = required::<WorkRequest>(ctx, &*context.store, id).await?;
    let records = ProjectRecords::read(ctx, &*context.store, &current.value.project_id).await?;
    if is_ended(current.value.state) || records.work().is_code_work_started(&current.value) {
        return Ok(());
    }
    end(ctx, context, &current, WorkRequestState::Cancelled).await?;
    stop_runs(ctx, context, &records.runs, &HashSet::from([id])).await?;
    Ok(())
}

/// Sends a started subtask whose parent revision changed its split to its owner's confirmation before any further work:
/// its analysis gains the parent-revision question. `requests` are the project's. Runs in the caller's transaction.
///
/// A revision not analysed yet, such as an answer recorded before the parent changed, shows that single question on the
/// latest analysis of the revisions it continues, and its queued analysis, which would read the replaced premise,
/// receives stop intent: started work is never left waiting where neither its owner nor Milo can move it.
pub(crate) async fn confirm_parent_revision(
    ctx: &Ctx,
    context: &Context,
    id: &str,
    actor_id: &str,
    requests: &[Entry<WorkRequest>],
) -> Result<()> {
    let current = required::<WorkRequest>(ctx, &*context.store, id).await?;
    let question = [PARENT_REVISED.into()];
    if let Some(analysis) = current.object().object("analysis") {
        let is_open = matches!(
            current.value.state,
            WorkRequestState::Ready | WorkRequestState::NeedsDecision | WorkRequestState::NeedsClarification
        );
        if is_open {
            confirm_changed_premises(ctx, context, &current, analysis, actor_id, question).await?;
        }
        return Ok(());
    }
    let Some(analysis) = continued_analysis(&current.value, requests) else { return Ok(()) };
    let analysis = analysis.clone().with("uncertainties", Value::Array(Vec::new()));
    stop_open_runs(ctx, context, &current.value).await?;
    confirm_changed_premises(ctx, context, &current, &analysis, actor_id, question).await
}

/// The latest analysis among the earlier revisions the request continues, as stored; None when none was analysed.
fn continued_analysis<'a>(request: &WorkRequest, requests: &'a [Entry<WorkRequest>]) -> Option<&'a Object> {
    let mut seen = HashSet::from([request.id.as_str()]);
    let mut predecessor_id = request.predecessor_id.as_deref();
    while let Some(id) = predecessor_id {
        let previous =
            requests.iter().find(|other| other.value.id == id && other.value.logical_key == request.logical_key)?;
        // Revisions that name each other end the walk.
        if !seen.insert(&previous.value.id) {
            return None;
        }
        if let Some(analysis) = previous.object().object("analysis") {
            return Some(analysis);
        }
        predecessor_id = previous.value.predecessor_id.as_deref();
    }
    None
}

/// Ends split parents whose every child, by its latest revision, merged, ended without a change or was cancelled,
/// recording it as the parent's requester's `request.completed`, and stops the children of a cancelled parent whose code
/// work has not started, together with their queued work, each in its own transaction after the admission check.
///
/// Children whose code work started, in this revision or one an answer replaced, keep their own lifecycle; their
/// cancellation is the owner's action, unless the parent's ticket ended, which ends them with it (see
/// [`end_split_from`]). A replaced parent revision does not end here: its newer revision settles its children.
pub async fn settle_splits(ctx: &Ctx, context: &Context) -> Result<()> {
    let store = &*context.store;
    for project in listed::<Project>(ctx, store, None).await? {
        let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(&project.value.id)).await?;
        if !requests.iter().any(|request| split_parent_id(&request.value).is_some()) {
            continue;
        }
        let records = ProjectRecords {
            requests,
            runs: listed(ctx, store, Some(&project.value.id)).await?,
            pulls: listed(ctx, store, Some(&project.value.id)).await?,
        };
        settle_project_splits(ctx, context, &records).await?;
    }
    Ok(())
}

async fn settle_project_splits(ctx: &Ctx, context: &Context, records: &ProjectRecords) -> Result<()> {
    let work = records.work();
    let requests = || records.requests.iter().map(|request| &request.value);
    // An answered or restarted subtask counts by its latest revision.
    let replaced = replaced_revisions(requests());
    let is_parent =
        |request: &&WorkRequest| matches!(request.state, WorkRequestState::Split | WorkRequestState::Cancelled);
    for parent in requests().filter(is_parent) {
        let is_own = |child: &&WorkRequest| {
            split_parent_id(child) == Some(&parent.id) && !replaced.contains(child.id.as_str())
        };
        let children: Vec<&WorkRequest> = requests().filter(is_own).collect();
        if children.is_empty() {
            continue;
        }
        if parent.state == WorkRequestState::Cancelled {
            stop_unstarted_children(ctx, context, &work, &children).await?;
        } else if !replaced.contains(parent.id.as_str()) && children.iter().all(|child| work.is_finished(child)) {
            complete_split(ctx, context, &parent.id).await?;
        }
    }
    Ok(())
}

async fn complete_split(ctx: &Ctx, context: &Context, parent_id: &str) -> Result<()> {
    let completed = atomic(&*context.store, ctx, |ctx| async move {
        context.check_control(&ctx).await?;
        let parent = required::<WorkRequest>(&ctx, &*context.store, parent_id).await?;
        if parent.value.state != WorkRequestState::Split {
            return Ok(());
        }
        end(&ctx, context, &parent, WorkRequestState::Done).await?;
        let WorkRequest { project_id, initiator_id, id, .. } = &parent.value;
        context.store.audit(&ctx, project_id, initiator_id, "request.completed", id, context.now())
    });
    completed.await
}

async fn stop_unstarted_children(
    ctx: &Ctx,
    context: &Context,
    work: &ProjectWork<'_>,
    children: &[&WorkRequest],
) -> Result<()> {
    for child in children {
        if work.is_code_work_started(child) || work.is_finished(child) {
            continue;
        }
        let stopped = atomic(&*context.store, ctx, |ctx| async move {
            context.check_control(&ctx).await?;
            stop_unstarted(&ctx, context, &child.id).await
        });
        stopped.await?;
    }
    Ok(())
}
