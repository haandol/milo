//! What a ticket's current state does to its requests, the subtasks split from them and their runs: it ends the work,
//! holds it, releases it, or has the ticket reviewed again. Everything here runs in the caller's transaction.

use std::collections::HashSet;

use base::Result;
use cstore::{
    EventConnection, Run, RunStatus, TicketReview, TicketSnapshot, TicketStatusRecord, WorkRequest,
    WorkRequestHoldReason, WorkRequestState,
};
use ctx::Ctx;
use domain::run_ended;
use jsjson::{Object, Value, obj};
use platform::{Context, LogKeys};
use records::{Entry, listed, put, required};
use requests::{cancellation_requested, end_split_from, split_from};
use rules::budget;
use work_domain::tickets::state_excludes;
use workscope::ticket::{Activity, REVIEW_LABEL, Tracker, routable, ticket_activity, written_by_milo};

use crate::snapshots::{identifier_of, requests_of, with_ticket};
use crate::{apply_edits, label_signal, labelled_pass, ticket_review_of};

/// The work a ticket's state concerns once it is committed.
#[derive(Default)]
pub(crate) struct Outcome {
    /// The runs it stopped, to interrupt here.
    pub stopped: Vec<String>,
    /// The held runs its release resumes.
    pub resume: Vec<String>,
}

/// A ticket's state and what one decision judges it under.
#[derive(Clone, Copy)]
pub(crate) struct Judged<'a> {
    pub connection: &'a EventConnection,
    pub actor_id: &'a str,
    pub project_id: &'a str,
    pub logical_key: &'a str,
    pub snapshot: &'a TicketSnapshot,
    pub settings: Option<&'a Tracker>,
    pub status: Option<&'a TicketStatusRecord>,
    pub read_at: i64,
}

/// What a ticket's state applies to.
struct Affected {
    /// The revisions of its logical request.
    requests: Vec<Entry<WorkRequest>>,
    /// The runs of those revisions.
    runs: Vec<Entry<Run>>,
    /// The runs of the subtasks split from them that have not been cancelled.
    subtask_runs: Vec<Entry<Run>>,
}

impl Affected {
    async fn read(ctx: &Ctx, context: &Context, project_id: &str, logical_key: &str) -> Result<Affected> {
        let store = &*context.store;
        let all = listed::<WorkRequest>(ctx, store, Some(project_id)).await?;
        let requests: Vec<_> =
            all.iter().filter(|request| request.value.logical_key == logical_key).cloned().collect();
        let ids: HashSet<&str> = requests.iter().map(|request| request.value.id.as_str()).collect();
        let subtasks = split_from(&values(&requests), &all).into_iter().map(|subtask| &subtask.value);
        let subtask_ids: HashSet<&str> = subtasks
            .filter(|subtask| subtask.state != WorkRequestState::Cancelled)
            .map(|subtask| subtask.id.as_str())
            .collect();
        let all_runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let of = |ids: &HashSet<&str>| -> Vec<Entry<Run>> {
            let is_theirs = |run: &&Entry<Run>| run.value.request_id.as_deref().is_some_and(|id| ids.contains(id));
            all_runs.iter().filter(is_theirs).cloned().collect()
        };
        let (runs, subtask_runs) = (of(&ids), of(&subtask_ids));
        Ok(Affected { requests, runs, subtask_runs })
    }

    /// The revisions that have not been cancelled.
    fn live(&self) -> Vec<&Entry<WorkRequest>> {
        self.requests.iter().filter(|request| request.value.state != WorkRequestState::Cancelled).collect()
    }

    /// The runs of the revisions, then those of their subtasks.
    fn all_runs(&self) -> impl Iterator<Item = &Entry<Run>> {
        self.runs.iter().chain(&self.subtask_runs)
    }
}

fn values(requests: &[Entry<WorkRequest>]) -> Vec<&WorkRequest> {
    requests.iter().map(|request| &request.value).collect()
}

/// Whether the run is executing or parked for a session.
fn is_executing(run: &Run) -> bool {
    run.status == RunStatus::Running || run.stage == "worker_waiting"
}

fn hold_reason(request: &WorkRequest) -> Option<WorkRequestHoldReason> {
    request.hold.get().map(|hold| hold.reason)
}

/// The effect of the ticket's current state: the end of its work, then what Milo's ticket review label says (see
/// [`review_again`]), then a hold or a release. None when it changes nothing.
pub(crate) async fn decide(ctx: &Ctx, context: &Context, judged: Judged<'_>) -> Result<Option<Outcome>> {
    let Judged { actor_id, project_id, snapshot, settings, .. } = judged;
    let mut affected = Affected::read(ctx, context, project_id, judged.logical_key).await?;
    // A state Milo wrote, such as review, is Milo's progress, never a person moving the ticket. Once a person moved the
    // ticket out of the work states, only a person brings it back: as Symphony selects work, only a state in the active
    // states releases that hold, so a transition of Milo's that landed late neither releases it nor keeps it from
    // releasing once the ticket is active again.
    let was_moved =
        affected.live().iter().any(|request| hold_reason(&request.value) == Some(WorkRequestHoldReason::Inactive));
    let states = settings.and_then(|settings| settings.states.as_ref());
    let state = snapshot.state.as_deref();
    let activity = if !was_moved && written_by_milo(state, judged.status, states) {
        Activity::Active
    } else {
        ticket_activity(state, settings)
    };
    if activity == Activity::Terminal {
        return close(ctx, context, judged, &affected).await;
    }
    let reviewing = review_again(ctx, context, judged, &affected).await?;
    if reviewing.is_some() {
        affected = Affected::read(ctx, context, project_id, judged.logical_key).await?;
    }
    // A state holds work only under the profile's active states, and a missing label only under its required labels, each
    // whether or not the other is named. A hold neither explains any more is released.
    let reason = if state_excludes(activity, settings) {
        Some(WorkRequestHoldReason::Inactive)
    } else if !routable(&snapshot.labels, settings) {
        Some(WorkRequestHoldReason::Unroutable)
    } else {
        None
    };
    let effect = match reason {
        Some(reason) => {
            let identifier = snapshot.identifier.as_deref();
            hold(ctx, context, actor_id, project_id, &affected, reason, identifier).await?
        }
        None => release(ctx, context, judged, &affected).await?,
    };
    let Some(mut stopped) = reviewing else { return Ok(effect) };
    let effect = effect.unwrap_or_default();
    stopped.extend(effect.stopped);
    Ok(Some(Outcome { stopped, resume: effect.resume }))
}

/// Releases the holds the ticket's state explained and names the runs they stopped, those of the subtasks included, which
/// continue where they stopped; work a hold kept from starting simply starts. A hold for the ticket's review is released
/// by the review's pass, never by the ticket's state. None when nothing was held.
async fn release(ctx: &Ctx, context: &Context, judged: Judged<'_>, affected: &Affected) -> Result<Option<Outcome>> {
    let store = &*context.store;
    let is_held = |request: &&Entry<WorkRequest>| {
        hold_reason(&request.value).is_some_and(|reason| reason != WorkRequestHoldReason::Review)
    };
    let held: Vec<_> = affected.requests.iter().filter(is_held).collect();
    if held.is_empty() {
        return Ok(None);
    }
    for request in &held {
        let record = request.object().clone().with("hold", Value::Null).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
        let (project_id, actor_id) = (judged.project_id, judged.actor_id);
        store.audit(ctx, project_id, actor_id, "request.released", &request.value.id, context.now())?;
    }
    let identifier = judged.snapshot.identifier.as_deref();
    log(context, "request.released", judged.project_id, &held, identifier, None);
    let is_resumed = |run: &&Entry<Run>| run.value.status == RunStatus::Cancelled && run.value.stage == "held";
    let resume = affected.all_runs().filter(is_resumed).map(|run| run.value.id.clone()).collect();
    Ok(Some(Outcome { stopped: Vec::new(), resume }))
}

/// Ends the work of a ticket in a terminal state as its source closing it does: work not started stops, running work is
/// asked to, and the subtasks split from its request end with it.
async fn close(ctx: &Ctx, context: &Context, judged: Judged<'_>, affected: &Affected) -> Result<Option<Outcome>> {
    let store = &*context.store;
    let ended = end_split_from(ctx, context, judged.project_id, &values(&affected.requests)).await?;
    let mut closed = affected.live();
    if closed.is_empty() && ended.subtasks.is_empty() {
        return Ok(None);
    }
    for request in &closed {
        let record = request.object().clone().with("state", WorkRequestState::Cancelled.as_str());
        let record = record.with("hold", Value::Null).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
    }
    let mut stopped = ended.interrupted_run_ids;
    for run in affected.runs.iter().filter(|run| !run_ended(run.value.status)) {
        put::<Run>(ctx, store, cancellation_requested(run, context.now()), run.value.revision).await?;
        if is_executing(&run.value) {
            stopped.push(run.value.id.clone());
        }
    }
    closed.extend(&ended.subtasks);
    for request in &closed {
        let (project_id, actor_id) = (judged.project_id, judged.actor_id);
        store.audit(ctx, project_id, actor_id, "request.source_closed", &request.value.id, context.now())?;
    }
    log(context, "ticket.closed", judged.project_id, &closed, judged.snapshot.identifier.as_deref(), None);
    Ok(Some(Outcome { stopped, resume: Vec::new() }))
}

/// Holds the requests of a ticket the read no longer returns, with the subtasks split from them, until it is seen again.
pub(crate) async fn vanished(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project_id: &str,
    logical_key: &str,
) -> Result<Option<Outcome>> {
    let affected = Affected::read(ctx, context, project_id, logical_key).await?;
    let identifier = identifier_of(values(&affected.requests));
    let reason = WorkRequestHoldReason::Missing;
    hold(ctx, context, actor_id, project_id, &affected, reason, identifier).await
}

/// A hold for the reason, since the request's earlier hold began or now.
fn hold_object(request: &WorkRequest, reason: WorkRequestHoldReason, now: i64) -> Object {
    let since = request.hold.get().map_or(now as f64, |hold| hold.since);
    obj! { "reason" => reason.as_str(), "since" => since }
}

/// The run's record with stop intent; it moves to stopping while it runs.
async fn stop_run(ctx: &Ctx, context: &Context, run: &Entry<Run>, now: i64, by_hold: bool) -> Result<()> {
    let mut record = budget::cancellation_requested(run.object().clone(), &run.value, now as f64, by_hold);
    if run.value.status == RunStatus::Running {
        record = record.with("stage", "stopping");
    }
    put::<Run>(ctx, &*context.store, record.with("updatedAt", now), run.value.revision).await?;
    Ok(())
}

/// Holds the live revisions for the ticket's state: no new run starts, and running work, or work parked for a session,
/// receives stop intent while its branch, pull request and usage stay. A revision held for its ticket's review keeps that
/// hold, which the ticket's state never releases. None when nothing was newly held or stopped.
async fn hold(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    project_id: &str,
    affected: &Affected,
    reason: WorkRequestHoldReason,
    identifier: Option<&str>,
) -> Result<Option<Outcome>> {
    let store = &*context.store;
    let live = affected.live();
    if live.is_empty() {
        return Ok(None);
    }
    for request in &live {
        let current = hold_reason(&request.value);
        if current == Some(reason) || current == Some(WorkRequestHoldReason::Review) {
            continue;
        }
        let hold = hold_object(&request.value, reason, context.now());
        let record = request.object().clone().with("hold", hold).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
    }
    let mut stopped = Vec::new();
    for run in affected.all_runs().filter(|run| is_executing(&run.value) && !run.value.cancel_requested) {
        stop_run(ctx, context, run, context.now(), true).await?;
        stopped.push(run.value.id.clone());
    }
    let newly: Vec<_> = live.into_iter().filter(|request| !request.value.hold.is_value()).collect();
    for request in &newly {
        store.audit(ctx, project_id, actor_id, "request.held", &request.value.id, context.now())?;
    }
    log(context, "request.held", project_id, &newly, identifier, Some(reason));
    let is_changed = !newly.is_empty() || !stopped.is_empty();
    Ok(is_changed.then_some(Outcome { stopped, resume: Vec::new() }))
}

/// Withdraws a review's verdict, audited as the actor's.
async fn withdraw(ctx: &Ctx, context: &Context, judged: Judged<'_>, review: &TicketReview, now: i64) -> Result<()> {
    let store = &*context.store;
    let current = required::<TicketReview>(ctx, store, &review.id).await?;
    let record = current.object().clone().with("withdrawnAt", now).with("updatedAt", now);
    put::<TicketReview>(ctx, store, record, review.revision).await?;
    store.audit(ctx, judged.project_id, judged.actor_id, "ticket_review.withdrawn", &review.id, now)
}

/// The requests from the newest, those created at the same time in the order given.
fn newest_first(mut requests: Vec<&Entry<WorkRequest>>) -> Vec<&Entry<WorkRequest>> {
    requests.sort_by(|a, b| b.value.created_at.total_cmp(&a.value.created_at));
    requests
}

/// Applies what Milo's ticket review label on the re-read ticket says, before the ticket's state holds or releases
/// anything:
///
/// - On a connection where the label is no signal (see [`label_signal`]), the edits recorded while it gated the ticket
///   become work input, so the newest content is reviewed as any changed content is.
/// - Where it is a signal, the label Milo confirmed for the newest verdict of the ticket, missing from a ticket read after
///   that confirmation, was taken off by a person. A label Milo never confirmed, because its write was refused or unclear,
///   is no signal either way. The verdict is withdrawn and the ticket's current content is reviewed again, however it
///   compares with the reviewed one: the newest recorded edit, a newer revision already waiting for its review, or else
///   the reviewed content itself as a new revision. The revisions the earlier review admitted are held for the review:
///   their running work receives stop intent and their queued work is cancelled, while their branch, pull request and
///   usage stay. As the new revision replaces them, none of that work continues; the review starts once it has ended, and
///   its pass releases the hold.
///
/// Answers the runs whose execution to interrupt; None when the label changed none of the requests.
async fn review_again(
    ctx: &Ctx,
    context: &Context,
    judged: Judged<'_>,
    affected: &Affected,
) -> Result<Option<Vec<String>>> {
    let store = &*context.store;
    let now = context.now();
    let live = affected.live();
    let live_values: Vec<&WorkRequest> = live.iter().map(|request| &request.value).collect();
    if !label_signal(context, judged.connection, judged.settings) {
        return Ok(apply_edits(ctx, context, &live_values).await?.then(Vec::new));
    }
    let Some((reviewed, review)) = newest_verdict(ctx, context, live).await? else { return Ok(None) };
    let is_labelled = judged.snapshot.labels.iter().any(|label| label == REVIEW_LABEL);
    let confirmed_at = review.label_confirmed_at.get().copied().unwrap_or(0.0);
    if !labelled_pass(Some(&review)) || is_labelled || judged.read_at as f64 <= confirmed_at {
        return Ok(None);
    }
    withdraw(ctx, context, judged, &review, now).await?;
    forget_label(ctx, context, judged.status, &review, now).await?;
    apply_edits(ctx, context, &live_values).await?;

    let group = requests_of(ctx, context, judged.project_id, judged.logical_key).await?;
    let current =
        newest_first(group.iter().filter(|request| request.value.state != WorkRequestState::Cancelled).collect());
    let input_id = match current.first() {
        Some(input) if input.value.id != reviewed.value.id => {
            // An edit back to content reviewed before is reviewed afresh too.
            if let Some(again) = ticket_review_of(ctx, context, &input.value).await? {
                withdraw(ctx, context, judged, &again, now).await?;
            }
            input.value.id.clone()
        }
        _ => {
            let record = same_content_again(context, judged, reviewed)?;
            put::<WorkRequest>(ctx, store, record, 0.0).await?.value.id
        }
    };
    let is_newly_held = |request: &&Entry<WorkRequest>| {
        request.value.id != input_id && hold_reason(&request.value) != Some(WorkRequestHoldReason::Review)
    };
    let newly: Vec<_> = current.into_iter().filter(is_newly_held).collect();
    for request in &newly {
        let hold = hold_object(&request.value, WorkRequestHoldReason::Review, now);
        let record = request.object().clone().with("hold", hold).with("updatedAt", now);
        put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
    }
    // The work of the earlier revisions and of the subtasks split from them stops; the new revision's own review goes on.
    let mut stopped = Vec::new();
    for run in affected.all_runs() {
        let is_unfinished = run.value.status == RunStatus::Queued || is_executing(&run.value);
        let is_input = run.value.request_id.as_ref() == Some(&input_id);
        if is_input || run.value.cancel_requested || !is_unfinished {
            continue;
        }
        stop_run(ctx, context, run, now, false).await?;
        if run.value.status != RunStatus::Queued {
            stopped.push(run.value.id.clone());
        }
    }
    for request in &newly {
        store.audit(ctx, judged.project_id, judged.actor_id, "request.held", &request.value.id, now)?;
    }
    let identifier = judged.snapshot.identifier.as_deref();
    let reason = Some(WorkRequestHoldReason::Review);
    log(context, "request.held", judged.project_id, &newly, identifier, reason);
    Ok(Some(stopped))
}

/// The newest of the live revisions with a verdict on its content, and that verdict, which says whether the label is
/// Milo's. A revision after it only waits for its review.
async fn newest_verdict<'a>(
    ctx: &Ctx,
    context: &Context,
    live: Vec<&'a Entry<WorkRequest>>,
) -> Result<Option<(&'a Entry<WorkRequest>, TicketReview)>> {
    for request in newest_first(live) {
        if request.value.unapplied != Some(true)
            && let Some(review) = ticket_review_of(ctx, context, &request.value).await?
        {
            return Ok(Some((request, review)));
        }
    }
    Ok(None)
}

/// Records that the label Milo confirmed for the review is gone, so that the next pass of the review writes it again.
async fn forget_label(
    ctx: &Ctx,
    context: &Context,
    status: Option<&TicketStatusRecord>,
    review: &TicketReview,
    now: i64,
) -> Result<()> {
    let marks = |status: &TicketStatusRecord| {
        status.ticket_review.get().is_some_and(|marks| marks.labeled && marks.digest == review.digest)
    };
    let Some(status) = status.filter(|status| marks(status)) else { return Ok(()) };
    let current = required::<TicketStatusRecord>(ctx, &*context.store, &status.id).await?;
    let record = current.object().clone();
    let marks = record.object("ticketReview").cloned().unwrap_or_default().with("labeled", false);
    let record = record.with("ticketReview", marks).with("updatedAt", now);
    put::<TicketStatusRecord>(ctx, &*context.store, record, status.revision).await?;
    Ok(())
}

/// The reviewed content as a new revision, received again.
fn same_content_again(context: &Context, judged: Judged<'_>, reviewed: &Entry<WorkRequest>) -> Result<Object> {
    let earlier = reviewed.object();
    let mut record = context
        .new_entity(judged.project_id)?
        .object()
        .with("title", &reviewed.value.title)
        .with("body", &reviewed.value.body);
    if let Some(source_body) = earlier.get("sourceBody") {
        record = record.with("sourceBody", source_body.clone());
    }
    if let Some(answers) = earlier.get("answers").filter(|answers| !answers.is_null()) {
        record = record.with("answers", answers.clone());
    }
    let record = record
        .with("initiatorId", judged.actor_id)
        .with("assigneeId", Value::Null)
        .with("logicalKey", &reviewed.value.logical_key)
        .with("predecessorId", &reviewed.value.id)
        .with("source", earlier.get("source").cloned().unwrap_or(Value::Null))
        .with("state", WorkRequestState::Received.as_str())
        .with("analysis", Value::Null)
        .with("decisionIds", Value::Array(Vec::new()));
    Ok(with_ticket(record, judged.snapshot))
}

/// Writes one operational log entry per request, with its ticket's identifier and the reason of its hold.
fn log(
    context: &Context,
    event: &str,
    project_id: &str,
    requests: &[&Entry<WorkRequest>],
    ticket: Option<&str>,
    reason: Option<WorkRequestHoldReason>,
) {
    for request in requests {
        let keys = LogKeys {
            project_id: Some(project_id),
            request_id: Some(&request.value.id),
            ticket,
            code: reason.map(WorkRequestHoldReason::as_str),
            ..LogKeys::default()
        };
        context.log(event, keys);
    }
}
