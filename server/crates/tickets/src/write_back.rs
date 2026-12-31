//! Showing each ticket-sourced request's progress on its ticket: which tickets are written and what each shows.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use cstore::{
    Baseline, EventConnection, EventConnectionWriteAccessState, Profile, Project, ProjectStatus, Pull, Run,
    RunKind, RunStatus, TicketTicketReviewStatus, WorkRequest, WorkRequestOrigin, WorkRequestState,
};
use ctx::Ctx;
use jsjson::{Value, obj};
use platform::{Context, hash, source_credential};
use records::{listed, put, required, stored};
use requests::{ProjectRecords, outdated_analysis, replaced_revisions, retried_review};
use rules::budget;
use store::{Redactor, atomic};
use work_domain::tickets::{TicketGroup, ticket_groups};
use workscope::ticket::{Shown, milo_cause, payload};

use crate::baseline_waits::{awaits_model, baseline_awaits_adoption};
use crate::edits::work_revision;
use crate::review_records::{Sealed, ticket_review_content, ticket_review_digest, ticket_review_seal};
use crate::reviews::{labelled_pass, needs_ticket_review, ticket_review_of};
use crate::settings::{capabilities, tracker};
use crate::snapshots::newest;
use crate::view::{Children, TicketReviewState, TicketView, latest_request, view_ticket};

/// The id of the status record of a logical request's ticket.
pub fn ticket_status_id(logical_key: &str) -> String {
    let mut id = hash(obj! { "ticket" => logical_key });
    id.truncate(32);
    id
}

/// How long a recorded answer to whether the credential may write holds before it is asked again.
fn access_recheck_ms(state: EventConnectionWriteAccessState) -> i64 {
    match state {
        EventConnectionWriteAccessState::Confirmed => 6 * 60 * 60_000,
        EventConnectionWriteAccessState::Unknown => 10 * 60_000,
        EventConnectionWriteAccessState::Denied => 60 * 60_000,
    }
}

/// Shows each ticket-sourced request's progress on its source ticket: one status comment kept current, stages that only
/// move forward and the marks of the ticket's review. Writes are best effort and never change the work they describe.
pub struct TicketWriteBack {
    pub(crate) context: Arc<Context>,
    /// When this process last began writing back each project's tickets.
    visited: Mutex<HashMap<String, i64>>,
}

/// The records of a project the views of its tickets are made from.
struct Shelf {
    project: Project,
    profile: Profile,
    records: ProjectRecords,
    baseline: Option<Baseline>,
    awaits_adoption: bool,
    awaits_model: bool,
    redactor: Redactor,
}

impl Shelf {
    fn requests(&self) -> impl Iterator<Item = &WorkRequest> {
        self.records.requests.iter().map(|request| &request.value)
    }

    fn runs(&self) -> Vec<&Run> {
        self.records.runs.iter().map(|run| &run.value).collect()
    }

    fn pulls(&self) -> Vec<&Pull> {
        self.records.pulls.iter().map(|pull| &pull.value).collect()
    }
}

impl TicketWriteBack {
    /// The write-back of the context's tickets.
    pub fn new(context: Arc<Context>) -> TicketWriteBack {
        TicketWriteBack { context, visited: Mutex::default() }
    }

    /// Writes back the tickets of every active project, starting no ticket's write at or after `until`, in milliseconds
    /// since the epoch. The projects visited longest ago come first, and a ticket already current needs no write, so what
    /// a bounded pass leaves is written by the next. A project's failure is its tickets' own; the next pass tries again.
    pub async fn reconcile_all(&self, ctx: &Ctx, until: Option<i64>) -> Result<()> {
        let mut projects = listed::<Project>(ctx, &*self.context.store, None).await?;
        {
            let visited = self.visited.lock().unwrap_or_else(PoisonError::into_inner);
            projects.sort_by_key(|project| visited.get(&project.value.id).copied());
        }
        for project in projects {
            if self.is_past(until) {
                break;
            }
            let Project { id, status, .. } = project.value;
            if status != ProjectStatus::Active {
                continue;
            }
            let now = self.context.now();
            self.visited.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), now);
            let _ = self.reconcile(ctx, &id, until).await;
        }
        Ok(())
    }

    fn is_past(&self, until: Option<i64>) -> bool {
        until.is_some_and(|until| self.context.now() >= until)
    }

    /// Writes back the project's tickets, starting no ticket's write at or after `until`. Nothing is written when the
    /// factory definition turns write-back off, and otherwise only through enabled connections that keep it on, of trackers
    /// that take it, whose credential is confirmed to have write permission, which is asked again after a while. What
    /// keeps one ticket from being written is recorded with that ticket.
    pub async fn reconcile(&self, ctx: &Ctx, project_id: &str, until: Option<i64>) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let profile = required::<Profile>(ctx, store, &project.profile_id).await?.value;
        if tracker(&profile).is_some_and(|tracker| tracker.write_back == Some(false)) {
            return Ok(());
        }
        let mut connections = listed::<EventConnection>(ctx, store, Some(project_id)).await?;
        connections.retain(|connection| {
            let EventConnection { enabled, write_back, provider, .. } = &connection.value;
            *enabled && *write_back != Some(false) && capabilities(context, *provider).write_back
        });
        if connections.is_empty() {
            return Ok(());
        }
        let shelf = self.shelf(ctx, project, profile).await?;
        for connection in connections {
            let connection = self.confirm_access(ctx, connection.value).await?;
            let access = connection.write_access.get().map(|access| access.state);
            if access != Some(EventConnectionWriteAccessState::Confirmed) {
                continue;
            }
            for ticket in ticket_groups(&connection, shelf.requests()) {
                // The ticket shows the revision its work goes by: an edit recorded while Milo's label gated the ticket is
                // only said to be there.
                let Some(latest) = work_revision(ticket.requests.iter().copied()) else { continue };
                let view = self.view(ctx, &shelf, &connection, &ticket, latest).await?;
                let Some(view) = view else { continue };
                if self.is_past(until) {
                    return Ok(());
                }
                // The failure is recorded with the ticket's status.
                let _ = self.write(ctx, &connection, latest, &view, tracker(&shelf.profile)).await;
            }
        }
        Ok(())
    }

    async fn shelf(&self, ctx: &Ctx, project: Project, profile: Profile) -> Result<Shelf> {
        let store = &*self.context.store;
        let records = ProjectRecords::read(ctx, store, &project.id).await?;
        let baseline = match project.baseline_id.as_deref() {
            Some(id) if !id.is_empty() => stored::<Baseline>(ctx, store, id).await?.map(|baseline| baseline.value),
            _ => None,
        };
        let runs: Vec<&Run> = records.runs.iter().map(|run| &run.value).collect();
        Ok(Shelf {
            awaits_adoption: baseline_awaits_adoption(baseline.as_ref(), &runs),
            awaits_model: awaits_model(ctx, store, &project, baseline.as_ref(), &runs).await?,
            redactor: store.redactor(ctx, &project.id).await?,
            project,
            profile,
            records,
            baseline,
        })
    }

    /// What the ticket shows, whose work goes by the revision `latest`; None when that is nothing.
    async fn view(
        &self,
        ctx: &Ctx,
        shelf: &Shelf,
        connection: &EventConnection,
        ticket: &TicketGroup<'_>,
        latest: &WorkRequest,
    ) -> Result<Option<TicketView>> {
        let context = &*self.context;
        let requests = &ticket.requests;
        let needed = needs_ticket_review(context, latest);
        let review = if needed { ticket_review_of(ctx, context, latest).await? } else { None };
        let review = review.as_ref();
        let payload = review.and_then(|review| payload(&Shown::from(review).record));
        let seal = review.map(|review| {
            let sealed = Sealed {
                digest: &review.digest,
                status: review.status,
                payload: payload.as_deref(),
                connection_id: &connection.id,
                object_id: ticket.object_id,
                project_id: &shelf.project.id,
            };
            ticket_review_seal(context, sealed)
        });
        let runs = shelf.runs();
        let state = TicketReviewState {
            needed,
            review,
            seal: seal.as_deref(),
            payload: payload.as_deref(),
            failed: needed && review.is_none() && has_given_up(shelf, &runs, latest, context.now())?,
            labelled: labelled_pass(review),
            unapplied: review.is_some_and(|review| was_edited(requests, &review.digest)),
            questions: later_questions(latest, review.map(|review| review.status), &shelf.redactor),
            awaits_model: shelf.awaits_model,
        };
        let applied = requests.iter().copied().filter(|request| request.unapplied != Some(true));
        let applied: Vec<&WorkRequest> = applied.collect();
        let children = children_of(shelf, latest);
        Ok(view_ticket(&applied, &runs, &shelf.pulls(), children, &state, shelf.awaits_adoption))
    }

    /// The connection with a current answer to whether its credential may write. Credentials and grants change, so the
    /// tracker is asked again after a while, and its answer is recorded with the connection.
    async fn confirm_access(&self, ctx: &Ctx, connection: EventConnection) -> Result<EventConnection> {
        let (context, store) = (&*self.context, &*self.context.store);
        let is_current = connection
            .write_access
            .get()
            .is_some_and(|access| access.checked_at > (context.now() - access_recheck_ms(access.state)) as f64);
        let Some(events) = context.events.as_deref().filter(|_| !is_current) else { return Ok(connection) };
        let secret = store.secret(ctx, &connection.project_id, &connection.credential_id).await?;
        let access = &events.ticket_access(ctx, &connection, &source_credential(secret)).await?;
        let id = &connection.id;
        let recorded = atomic(store, ctx, |ctx| async move {
            let current = required::<EventConnection>(&ctx, store, id).await?;
            let answer = obj! {
                "state" => access.state.as_str(),
                "reason" => Value::or_null(access.reason.as_ref()),
                "checkedAt" => context.now(),
            };
            let record = current.object().clone().with("writeAccess", answer).with("updatedAt", context.now());
            put::<EventConnection>(&ctx, store, record, current.value.revision).await
        });
        Ok(recorded.await?.value)
    }
}

/// Whether the ticket's newest content is an edit recorded but not used, other than the reviewed content.
fn was_edited(requests: &[&WorkRequest], reviewed_digest: &str) -> bool {
    let edits = requests.iter().copied().filter(|request| request.unapplied == Some(true));
    latest_request(edits).is_some_and(|edit| {
        let (title, body) = ticket_review_content(edit);
        ticket_review_digest(title, body) != reviewed_digest
    })
}

/// The progress of the split of the ticket's work revision; None when it was not split. The subtasks of earlier revisions
/// were carried over to it, started afresh as new revisions, or stopped with the split they belonged to. Each subtask
/// counts by its latest revision.
fn children_of(shelf: &Shelf, latest: &WorkRequest) -> Option<Children> {
    let replaced = replaced_revisions(shelf.requests());
    let work = shelf.records.work();
    let mut children = Children { finished: 0, total: 0 };
    for request in shelf.requests() {
        let is_child = request.origin.get() == Some(&WorkRequestOrigin::Subtask)
            && request.parent_id.get() == Some(&latest.id)
            && !replaced.contains(request.id.as_str());
        if is_child {
            children.total += 1;
            children.finished += usize::from(work.is_finished(request));
        }
    }
    Some(children).filter(|children| children.total > 0)
}

/// What a later analysis asks the requester of a content whose review passed, without the project's secrets. Milo's own
/// causes are no question for the requester (see [`milo_cause`]).
fn later_questions(
    latest: &WorkRequest,
    verdict: Option<TicketTicketReviewStatus>,
    redactor: &Redactor,
) -> Vec<String> {
    let is_asking =
        verdict == Some(TicketTicketReviewStatus::Passed) && latest.state == WorkRequestState::NeedsClarification;
    let questions = latest.analysis.iter().filter(|_| is_asking).flat_map(|analysis| &analysis.uncertainties);
    questions.filter(|question| milo_cause(question).is_none()).map(|question| redactor.redact(question)).collect()
}

/// Whether a ticket request without a verdict ended because its latest analysis failed for good. One that is analysed
/// again still waits: on the current baseline, or, while the request's limits last, after a model failure, a stopped
/// session, a malformed answer or an unrecorded verdict.
fn has_given_up(shelf: &Shelf, runs: &[&Run], latest: &WorkRequest, now: i64) -> Result<bool> {
    let analyses = runs
        .iter()
        .copied()
        .filter(|run| run.kind == RunKind::Analysis && run.request_id.as_ref() == Some(&latest.id));
    let analysis = newest(analyses, |run| run.created_at);
    let Some(analysis) = analysis.filter(|run| run.status == RunStatus::Failed) else { return Ok(false) };
    let baseline_id = shelf.project.baseline_id.as_deref();
    if outdated_analysis(analysis, baseline_id, shelf.baseline.as_ref()) {
        return Ok(false);
    }
    if !retried_review(analysis) {
        return Ok(true);
    }
    let used = budget::used(runs.iter().copied(), analysis, now as f64)?;
    let limits = budget::run_budget(analysis).limits;
    Ok(used.active_ms >= limits.active_ms
        || used.rounds >= limits.rounds
        || budget::tokens_reached(runs.iter().copied(), analysis))
}
