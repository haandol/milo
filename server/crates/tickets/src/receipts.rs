//! The receipt of a tracker's event: what the event does to the requests of its ticket or alarm, recorded once.

use base::Result;
use cruntime::EventKind;
use cstore::{
    EventConnection, EventReceipt, Profile, Project, ProjectStatus, Role, Run, TicketSnapshot, TicketStatusRecord,
    User, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, code_of, ensure, run_ended};
use events::TicketEvent;
use jsjson::Value;
use platform::hash_text;
use records::{Entry, listed, put, required, stored};
use requests::{cancellation_requested, end_split_from};
use store::atomic;
use work_domain::tickets::{ticket_key, ticket_snapshot};

use crate::edits::work_revision;
use crate::polls::ForeignEvent;
use crate::revisions::Arrival;
use crate::settings::{capabilities, tracker};
use crate::snapshots::{newest, newly_observed, requests_of};
use crate::{Intake, ticket_status_id};

/// How far apart Milo's completion of a ticket and the closed event its tracker makes of it may be.
const ECHO_MS: f64 = 10.0 * 60_000.0;

/// What an event is taken in under.
pub(crate) struct Scope {
    pub connection: EventConnection,
    /// The requester of the work the event starts.
    pub actor: User,
    pub project: Project,
}

impl Intake {
    /// Takes in a polled event of the connection and answers the request revision it recorded, if any. An event outside
    /// the ticket event contract is `invalid_input`. The receipt and its logical request commit together, so a concurrent
    /// repeated read does no harm.
    ///
    /// - The ticket's state, labels, priority, identifier and creation time are kept on its requests. When the adopted
    ///   profile selects tickets, only an eligible one starts work: an ineligible ticket creates no request, or no new
    ///   revision, until an event shows it eligible. Moving into the selection then creates the request, and a request
    ///   cancelled while its ticket was outside starts again. Without a selection every creation and content change is
    ///   taken.
    /// - Milo's own closing of a ticket it completed comes back as an echo that cancels nothing. Any other newer closing
    ///   cancels the ticket's requests, the subtasks split from them and their unfinished work.
    /// - A content change of a ticket whose reviewed revision passed, which carries Milo's confirmed ticket review label
    ///   on the event and comes through a connection where that label is a signal (see
    ///   [`label_signal`](crate::label_signal)) is recorded as an input revision but not used (`unapplied`): the reviewed
    ///   revision stays the work input until a person takes the label off. Any other content change first applies the
    ///   edits recorded that way, so the newest content is what the next review reads.
    /// - A removal that is the newest word on the ticket is passed on once the receipt is committed (see
    ///   [`Removals`](crate::Removals)).
    pub async fn receive(
        &self,
        ctx: &Ctx,
        connection_id: &str,
        event: &TicketEvent,
    ) -> Result<Option<Entry<WorkRequest>>> {
        let store = &*self.context.store;
        cruntime::validate("ticketEvent", jsjson::encode(event)?.as_bytes()).map_err(|_| ForeignEvent)?;
        let TicketEvent { object_id, revision, kind, .. } = event;
        let receipt_id = &hash_text(format!("{connection_id}:{object_id}:{revision}:{}", kind.as_str()));
        let taken =
            atomic(store, ctx, |ctx| async move { self.take_in(&ctx, connection_id, receipt_id, event).await });
        let (request, removed) = match taken.await {
            Ok(taken) => taken,
            Err(error) if code_of(&error) == Code::Conflict => {
                // Another delivery can commit the same receipt while this transaction uses up its attempts. That exact
                // committed result is confirmed under current authority, and the write is not made again.
                let scope = self.scope(ctx, connection_id, event).await?;
                if scope.is_none() || stored::<EventReceipt>(ctx, store, receipt_id).await?.is_some() {
                    return Ok(None);
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        // The receipt is committed: a hold that fails here is left to the next re-read, which sees the same.
        if removed && let Some(removals) = &self.removals {
            let _ = removals.removed(ctx, connection_id, object_id).await;
        }
        Ok(request)
    }

    /// The connection, the actor and the project an event is taken in under; None when the event is skipped, as one of a
    /// kind the connection does not take or whose text lacks its filter is.
    ///
    /// The connection must be enabled and its tracker's events work, and the project not disconnected (`not_ready`
    /// otherwise). The connection's owner must still administer the project: a ticket becomes work only on the word of
    /// someone who may connect event sources, so an owner who lost that role rejects the event with `forbidden` instead
    /// of having it recorded. The owner becomes the requester of the work. For a connection the installation agent made
    /// the project's human administrator takes the owner's place, and the event waits for one (see
    /// [`platform::Context::on_behalf_of`]).
    async fn scope(&self, ctx: &Ctx, connection_id: &str, event: &TicketEvent) -> Result<Option<Scope>> {
        let context = &*self.context;
        let connection = required::<EventConnection>(ctx, &*context.store, connection_id).await?.value;
        let is_taken = connection.enabled && capabilities(context, connection.provider).intake;
        ensure(is_taken, Code::NotReady)?;
        let actor = context.on_behalf_of(ctx, &connection.owner_id, &connection.project_id).await?;
        let project = context.project(ctx, &actor.id, &connection.project_id, Role::Admin).await?;
        ensure(project.status != ProjectStatus::Disconnected, Code::NotReady)?;
        // A removal starts no work; like a re-read, it holds work the connection took in, whatever its kinds.
        let is_wanted = event.kind == EventKind::Removed
            || (connection.allowed_kinds.iter().any(|kind| event.kind == *kind)
                && format!("{}\n{}", event.title, event.body).contains(&connection.filter));
        Ok(is_wanted.then_some(Scope { connection, actor, project }))
    }

    /// Records the event in the caller's transaction. Answers the request revision it recorded, and whether it is the
    /// newest word on the ticket and that word its removal.
    async fn take_in(
        &self,
        ctx: &Ctx,
        connection_id: &str,
        receipt_id: &str,
        event: &TicketEvent,
    ) -> Result<(Option<Entry<WorkRequest>>, bool)> {
        let (context, store) = (&*self.context, &*self.context.store);
        let Some(scope) = self.scope(ctx, connection_id, event).await? else { return Ok((None, false)) };
        let is_identified = !event.revision.is_empty() && !event.object_id.is_empty();
        ensure(event.occurred_at.is_finite() && is_identified, Code::InvalidInput)?;
        if stored::<EventReceipt>(ctx, store, receipt_id).await?.is_some() {
            return Ok((None, false));
        }
        let project_id = &scope.project.id;
        let mut receipts = listed::<EventReceipt>(ctx, store, Some(project_id)).await?;
        receipts.retain(|receipt| {
            receipt.value.connection_id == connection_id && receipt.value.object_id == event.object_id
        });
        let prior =
            newest(receipts.iter().map(|receipt| &receipt.value), |receipt: &&EventReceipt| receipt.occurred_at);
        let logical_key = &ticket_key(connection_id, &event.object_id);
        let group = &requests_of(ctx, context, project_id, logical_key).await?;
        let previous = newest(group, |request| request.value.created_at);
        let snapshot = event.ticket.as_ref().map(|ticket| ticket_snapshot(ticket, context.now() as f64));
        let profile = required::<Profile>(ctx, store, &scope.project.profile_id).await?.value;
        let status = stored::<TicketStatusRecord>(ctx, store, &ticket_status_id(logical_key)).await?;

        let is_newer = prior.is_none_or(|prior| event.occurred_at > prior.occurred_at);
        let mut request = None;
        match event.kind {
            _ if !is_newer => {}
            EventKind::Closed if is_echo(event, status.map(|status| status.value).as_ref(), previous) => {
                self.observe(ctx, group, previous, snapshot.as_ref()).await?;
            }
            EventKind::Closed => self.close(ctx, project_id, logical_key, snapshot.as_ref()).await?,
            EventKind::Created | EventKind::Updated | EventKind::Alarm => {
                let arrival = Arrival {
                    scope: &scope,
                    event,
                    logical_key,
                    group,
                    previous,
                    prior,
                    snapshot: snapshot.as_ref(),
                    settings: tracker(&profile),
                };
                request = self.revise(ctx, arrival).await?;
                if request.is_none() {
                    self.observe(ctx, group, previous, snapshot.as_ref()).await?;
                }
            }
            EventKind::Recovered | EventKind::Removed => {}
        }

        let concerned = request.as_ref().or(previous).map(|request| &request.value.id);
        let title = store.redact(ctx, project_id, &event.title).await?;
        let body = store.redact(ctx, project_id, &event.body).await?;
        let record = context
            .entity(project_id, receipt_id)
            .object()
            .with("connectionId", connection_id)
            .with("objectId", &event.object_id)
            .with("sourceRevision", &event.revision)
            .with("occurredAt", event.occurred_at)
            .with("kind", event.kind.as_str())
            .with("title", title)
            .with("body", body)
            .with("url", self.redacted_link(ctx, project_id, event).await?)
            .with("requestId", Value::or_null(concerned));
        put::<EventReceipt>(ctx, store, record, 0.0).await?;
        store.audit(ctx, project_id, &scope.actor.id, "event.received", receipt_id, context.now())?;
        Ok((request, is_newer && event.kind == EventKind::Removed))
    }

    /// The event's link without the project's secrets; null when it has none.
    pub(crate) async fn redacted_link(&self, ctx: &Ctx, project_id: &str, event: &TicketEvent) -> Result<Value> {
        match event.url.as_deref() {
            Some(url) if !url.is_empty() => Ok(self.context.store.redact(ctx, project_id, url).await?.into()),
            _ => Ok(Value::Null),
        }
    }

    /// Keeps the ticket as the event shows it on the latest revision and on the one work goes by, which differ while an
    /// edit recorded under Milo's ticket review label is the latest.
    async fn observe(
        &self,
        ctx: &Ctx,
        group: &[Entry<WorkRequest>],
        previous: Option<&Entry<WorkRequest>>,
        snapshot: Option<&TicketSnapshot>,
    ) -> Result<()> {
        let work = work_revision(group.iter().map(|request| &request.value));
        let is_work = |request: &&Entry<WorkRequest>| {
            work.is_some_and(|work| work.id == request.value.id)
                && previous.is_none_or(|previous| previous.value.id != request.value.id)
        };
        for request in previous.into_iter().chain(group.iter().filter(is_work)) {
            if let Some(record) = newly_observed(request, snapshot) {
                let record = record.with("updatedAt", self.context.now());
                put::<WorkRequest>(ctx, &*self.context.store, record, request.value.revision).await?;
            }
        }
        Ok(())
    }

    /// Cancels the requests of a closed ticket and the subtasks split from them, and asks their unfinished runs to stop.
    async fn close(
        &self,
        ctx: &Ctx,
        project_id: &str,
        logical_key: &str,
        snapshot: Option<&TicketSnapshot>,
    ) -> Result<()> {
        let (context, store) = (&*self.context, &*self.context.store);
        let closed = requests_of(ctx, context, project_id, logical_key).await?;
        let parents: Vec<&WorkRequest> = closed.iter().map(|request| &request.value).collect();
        end_split_from(ctx, context, project_id, &parents).await?;
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        for request in &closed {
            let record = newly_observed(request, snapshot).unwrap_or_else(|| request.object().clone());
            let record =
                record.with("state", WorkRequestState::Cancelled.as_str()).with("updatedAt", context.now());
            put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
            let is_open = |run: &&Entry<Run>| {
                run.value.request_id.as_ref() == Some(&request.value.id) && !run_ended(run.value.status)
            };
            for run in runs.iter().filter(is_open) {
                put::<Run>(ctx, store, cancellation_requested(run, context.now()), run.value.revision).await?;
            }
        }
        Ok(())
    }
}

/// Whether a closing is only the echo of Milo's own completion: it follows that completion closely, and no request came
/// after it. A later closing is a person's.
fn is_echo(
    event: &TicketEvent,
    status: Option<&TicketStatusRecord>,
    previous: Option<&Entry<WorkRequest>>,
) -> bool {
    let done = status.and_then(|status| status.transitions.done);
    done.is_some_and(|done| {
        (done - ECHO_MS..=done + ECHO_MS).contains(&event.occurred_at)
            && previous.is_none_or(|previous| previous.value.created_at <= done)
    })
}
