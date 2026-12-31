//! The request revision an event starts.

use base::Result;
use cruntime::EventKind;
use cstore::{
    EventReceipt, EventReceiptKind, Pull, Run, TicketReviewSection, TicketSnapshot, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use events::TicketEvent;
use factory_loop_domain::request_end;
use jsjson::{Object, Value, obj};
use records::{Entry, listed, put};
use rules::request_answers::body_with_answers;
use work_domain::tickets::{eligible_ticket, selects_tickets};
use workscope::ticket::{REVIEW_LABEL, Tracker, read_section, without_section};

use crate::Intake;
use crate::edits::{apply_edits, work_revision};
use crate::receipts::Scope;
use crate::reviews::{labelled_pass, ticket_review_of};
use crate::settings::{capabilities, label_signal};
use crate::snapshots::with_ticket;

/// What an event that may start a request revision is judged by.
pub(crate) struct Arrival<'a> {
    pub scope: &'a Scope,
    pub event: &'a TicketEvent,
    pub logical_key: &'a str,
    /// The requests of the ticket or alarm so far.
    pub group: &'a [Entry<WorkRequest>],
    /// The latest of them, whether work goes by it or not.
    pub previous: Option<&'a Entry<WorkRequest>>,
    /// The latest event recorded before.
    pub prior: Option<&'a EventReceipt>,
    /// The ticket as the event shows it; none for an alarm.
    pub snapshot: Option<&'a TicketSnapshot>,
    pub settings: Option<&'a Tracker>,
}

impl Intake {
    /// Records the request revision a created, updated or alarm event starts. None when it starts none: the ticket is not
    /// eligible, its content or its return to the selection is no news, or the alarm's latest request has not ended, so
    /// that the alarm firing again is that request's.
    pub(crate) async fn revise(&self, ctx: &Ctx, arrival: Arrival<'_>) -> Result<Option<Entry<WorkRequest>>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let Arrival { scope, event, previous, snapshot, settings, .. } = arrival;
        let project_id = &scope.project.id;
        let has_tickets = capabilities(context, scope.connection.provider).tickets;
        // Alarms are not tickets: ticket selection never holds them back.
        let is_selecting = has_tickets && selects_tickets(settings);
        if is_selecting && !eligible_ticket(snapshot, settings) {
            return Ok(None);
        }
        let is_alarm = event.kind == EventKind::Alarm;
        if let Some(previous) = previous.filter(|_| is_alarm)
            && !self.has_ended(ctx, &previous.value).await?
        {
            return Ok(None);
        }

        let title = store.redact(ctx, project_id, &event.title).await?;
        // Milo's own ticket review section is not the ticket's content: it neither makes a revision nor is reviewed.
        let content = if has_tickets { without_section(&event.body) } else { event.body.as_str().into() };
        let source_body = store.redact(ctx, project_id, &content.well_formed()).await?;
        // Recorded clarification answers stay part of the request across later source revisions.
        let answers = previous.and_then(|previous| previous.object().array("answers")).unwrap_or_default();
        let body = body_with_answers(&source_body, answers)?;
        let is_changed = previous
            .is_some_and(|previous| previous.value.body != body.well_formed() || previous.value.title != title);
        // A request cancelled with the ticket's closing, or while the ticket was outside the selection, starts again.
        let starts_again = previous.is_some_and(|previous| {
            let was_outside =
                previous.value.ticket.get().is_some_and(|ticket| !eligible_ticket(Some(ticket), settings));
            let was_closed = arrival.prior.is_some_and(|prior| prior.kind == EventReceiptKind::Closed);
            previous.value.state == WorkRequestState::Cancelled && (was_closed || (is_selecting && was_outside))
        });
        if previous.is_some() && !is_changed && !is_alarm && !starts_again {
            return Ok(None);
        }

        // The section the body carries is kept with the revision, so that a verdict Milo lost is recovered from it
        // without reading the ticket's receipts again.
        let section = match has_tickets {
            true => read_section(store.redact(ctx, project_id, &event.body).await?),
            false => None,
        };
        let is_unapplied = has_tickets && is_changed && self.is_gated(ctx, &arrival).await?;
        if !is_unapplied {
            let group: Vec<&WorkRequest> = arrival.group.iter().map(|request| &request.value).collect();
            apply_edits(ctx, context, &group).await?;
        }

        let mut record = context.new_entity(project_id)?.object().with("title", title).with("body", body);
        if !answers.is_empty() {
            record = record.with("sourceBody", source_body).with("answers", answers);
        }
        let source = obj! {
            "provider" => scope.connection.provider.as_str(),
            "objectId" => &event.object_id,
            "revision" => &event.revision,
            "url" => self.redacted_link(ctx, project_id, event).await?,
        };
        record = record
            .with("initiatorId", &scope.actor.id)
            .with("assigneeId", Value::Null)
            .with("logicalKey", arrival.logical_key)
            .with("predecessorId", Value::or_null(previous.map(|previous| &previous.value.id)))
            .with("source", source)
            .with("state", WorkRequestState::Received.as_str())
            .with("analysis", Value::Null)
            .with("decisionIds", Value::Array(Vec::new()));
        if let Some(snapshot) = snapshot {
            record = with_ticket(record, snapshot);
        }
        if let Some(section) = &section {
            record = record.with("ticketReviewSection", section_object(section));
        }
        if is_unapplied {
            record = record.with("unapplied", true);
        }
        Ok(Some(put(ctx, store, record, 0.0).await?))
    }

    /// Whether an edit of the ticket is recorded but not used: its content passed the review and Milo's confirmed label
    /// is on it. Work keeps the reviewed content, and the person decides when it is reviewed again by taking the label
    /// off.
    async fn is_gated(&self, ctx: &Ctx, arrival: &Arrival<'_>) -> Result<bool> {
        let context = &*self.context;
        let work = work_revision(arrival.group.iter().map(|request| &request.value));
        let Some(work) = work.filter(|work| work.state != WorkRequestState::Cancelled) else { return Ok(false) };
        let is_labelled =
            arrival.snapshot.is_some_and(|ticket| ticket.labels.iter().any(|label| label == REVIEW_LABEL));
        if !is_labelled || !label_signal(context, &arrival.scope.connection, arrival.settings) {
            return Ok(false);
        }
        Ok(labelled_pass(ticket_review_of(ctx, context, work).await?.as_ref()))
    }

    /// Whether a request's work ended: it is done, or it ended as the measures of the factory loop see it by its own runs
    /// and the pull requests they delivered (see [`request_end`]).
    async fn has_ended(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool> {
        let store = &*self.context.store;
        // Such a request ended whatever its runs and pull requests are.
        if matches!(
            request.state,
            WorkRequestState::Done | WorkRequestState::Cancelled | WorkRequestState::NoChange
        ) {
            return Ok(true);
        }
        let runs = listed::<Run>(ctx, store, Some(&request.project_id)).await?;
        let own: Vec<&Run> =
            runs.iter().map(|run| &run.value).filter(|run| run.request_id.as_ref() == Some(&request.id)).collect();
        // Without runs of its own it delivered no pull request.
        if own.is_empty() {
            return Ok(request_end(request, &[], &[]).is_some());
        }
        let pulls = listed::<Pull>(ctx, store, Some(&request.project_id)).await?;
        let theirs: Vec<&Pull> = pulls
            .iter()
            .map(|pull| &pull.value)
            .filter(|pull| own.iter().any(|run| run.id == pull.run_id))
            .collect();
        Ok(request_end(request, &own, &theirs).is_some())
    }
}

fn section_object(section: &TicketReviewSection) -> Object {
    obj! {
        "status" => section.status.as_str(),
        "seal" => &section.seal,
        "payload" => Value::or_null(section.payload.as_ref()),
    }
}
