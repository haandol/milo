//! The review of a ticket request's content: the one record of each content, its recovery from the ticket's own section
//! once Milo lost it, and its withdrawal.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{
    EventConnection, EventProvider, RequestSourceProvider, TicketReview, TicketReviewBasis,
    TicketTicketReviewStatus, WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::Value;
use platform::{Context, LogKeys};
use records::{Entry, listed, put, required, stored};
use requests::TicketReviews;
use work_domain::tickets::ticket_key;
use workscope::ticket::{REVIEW_LABEL, Shown, milo_caused_failure, read_payload};

use crate::review_records::{Origin, Reviewed, Sealed, review_object, ticket_review_seal};
use crate::settings::{capabilities, is_set, label_signal, profile_of, tracker};

/// The rules of ticket reviews as the features that these build on ask them.
pub struct Reviews(pub Arc<Context>);

#[async_trait]
impl TicketReviews for Reviews {
    fn needs_ticket_review(&self, request: &WorkRequest) -> bool {
        needs_ticket_review(&self.0, request)
    }

    async fn passed_ticket_review(&self, ctx: &Ctx, request: &WorkRequest) -> Result<bool> {
        Ok(passed_ticket_review(ctx, &self.0, request).await?.is_some())
    }
}

/// Whether the review is a pass whose label Milo confirmed on the ticket and nobody has taken off since.
pub fn labelled_pass(review: Option<&TicketReview>) -> bool {
    review.is_some_and(|review| {
        review.status == TicketTicketReviewStatus::Passed
            && is_set(&review.label_confirmed_at)
            && !is_set(&review.withdrawn_at)
    })
}

/// Whether a request is a ticket request, whose analysis is its ticket's review: one a ticket connection took in.
/// Alarms, direct requests and the subtasks and discoveries Milo made are analysed without one.
pub fn needs_ticket_review(context: &Context, request: &WorkRequest) -> bool {
    // A direct request has no tracker.
    let provider = EventProvider::parse(request.source.provider.as_str());
    !request.origin.is_value() && provider.is_some_and(|provider| capabilities(context, provider).tickets)
}

/// The review of the request's ticket content as recorded now. None when there is none yet, or when a person took
/// Milo's label off its pass, which withdrew it until the content is reviewed again.
pub async fn ticket_review_of(ctx: &Ctx, context: &Context, request: &WorkRequest) -> Result<Option<TicketReview>> {
    let review = stored::<TicketReview>(ctx, &*context.store, &Reviewed::of(request).id).await?;
    Ok(review.map(|review| review.value).filter(|review| !is_set(&review.withdrawn_at)))
}

/// The passed review of a ticket request's content, whose items its work receives; None for any other request.
pub async fn passed_ticket_review(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
) -> Result<Option<TicketReview>> {
    if !needs_ticket_review(context, request) {
        return Ok(None);
    }
    let review = ticket_review_of(ctx, context, request).await?;
    Ok(review.filter(|review| review.status == TicketTicketReviewStatus::Passed))
}

/// The ticket connection a ticket request came through; None once it is gone.
async fn ticket_connection(ctx: &Ctx, context: &Context, request: &WorkRequest) -> Result<Option<EventConnection>> {
    let connections = listed::<EventConnection>(ctx, &*context.store, Some(&request.project_id)).await?;
    let is_theirs = |connection: &EventConnection| {
        request.source.provider == *connection.provider.as_str()
            && ticket_key(&connection.id, &request.source.object_id) == request.logical_key
    };
    Ok(connections.into_iter().map(|connection| connection.value).find(is_theirs))
}

/// Records the verdict the analysis `run_id` reached on a ticket request's content, in the caller's transaction, its
/// texts without the project's secrets, and audits it as `ticket_review.<status>`. Answers the review as stored.
///
/// A verdict is written once and never changes (`conflict`), unless a person withdrew it by taking Milo's label off: then
/// this review replaces it.
pub async fn record_ticket_review(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
    run_id: &str,
    review: &Shown,
) -> Result<Entry<TicketReview>> {
    let store = &*context.store;
    let reviewed = Reviewed::of(request);
    let earlier = stored::<TicketReview>(ctx, store, &reviewed.id).await?;
    let connection = ticket_connection(ctx, context, request).await?;
    let origin = Origin {
        basis: TicketReviewBasis::Analysis,
        connection_id: connection.as_ref().map_or("", |connection| &connection.id),
        run_id: Some(run_id),
        label_confirmed_at: None,
    };
    let record = review_object(ctx, context, request, &reviewed, review, origin).await?;
    let withdrawn = earlier.filter(|earlier| is_set(&earlier.value.withdrawn_at));
    let expected = withdrawn.map_or(0.0, |withdrawn| withdrawn.value.revision);
    let recorded = put::<TicketReview>(ctx, store, record, expected).await?;
    let action = format!("ticket_review.{}", review.status.as_str());
    store.audit(ctx, &request.project_id, "system", &action, &reviewed.id, context.now())?;
    Ok(recorded)
}

/// Settles what a ticket request's content needs before its analysis starts, in the caller's transaction, and answers
/// the content's record; None when it has none and the analysis reviews it. `request` is the revision as read: one that
/// changed since is a `conflict` where it has to be written.
///
/// - Without a record of the content, the ticket's own review section is its record when Milo wrote it for this very
///   content, verdict, record and ticket, which its seal says, and, for a pass on a connection where Milo's label is a
///   signal (see [`label_signal`]), the ticket carries that label. A recovered record has the basis `ticket` and is
///   audited as `ticket_review.recovered`.
/// - A record a person withdrew by taking Milo's label off is no record, and the section that shows it is no basis
///   either: the content is reviewed again.
/// - A failed content is not reviewed again: the request waits for the requester to edit the ticket
///   (`needs_clarification`) without an analysis.
pub async fn settle_ticket_review(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
) -> Result<Option<TicketReview>> {
    let store = &*context.store;
    let reviewed = Reviewed::of(request);
    let review = match stored::<TicketReview>(ctx, store, &reviewed.id).await? {
        Some(review) if is_set(&review.value.withdrawn_at) => return Ok(None),
        Some(review) => review.value,
        None => match recover_review(ctx, context, request, &reviewed).await? {
            Some(review) => review,
            None => return Ok(None),
        },
    };
    let is_waiting = request.state == WorkRequestState::NeedsClarification;
    if review.status == TicketTicketReviewStatus::Failed && !is_waiting {
        let current = required::<WorkRequest>(ctx, store, &request.id).await?;
        ensure(current.value.revision == request.revision, Code::Conflict)?;
        let record = current.object().clone();
        let record =
            record.with("state", WorkRequestState::NeedsClarification.as_str()).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, record, request.revision).await?;
    }
    Ok(Some(review))
}

/// Records the review the ticket's own section holds for this content, which Milo has no record of; None when the
/// section is no basis for one.
///
/// The section is the one the body carried when the request revision was taken in. Its machine-readable record reads as
/// one, its seal is Milo's own for this content, verdict, record and ticket, and for a pass on a connection where Milo's
/// label is a signal the ticket carried the label when it was last read, which then counts as Milo's confirmed label of
/// the pass.
async fn recover_review(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
    reviewed: &Reviewed,
) -> Result<Option<TicketReview>> {
    let store = &*context.store;
    let Some(section) = request.ticket_review_section.get() else { return Ok(None) };
    let payload = section.payload.as_deref().filter(|payload| !payload.is_empty());
    let Some(payload) = payload.filter(|_| request.source.provider != RequestSourceProvider::Direct) else {
        return Ok(None);
    };
    let Some(record) = read_payload(section.status, payload) else { return Ok(None) };
    let Some(connection) = ticket_connection(ctx, context, request).await? else { return Ok(None) };
    let sealed = Sealed {
        digest: &reviewed.digest,
        status: section.status,
        payload: Some(payload),
        connection_id: &connection.id,
        object_id: &request.source.object_id,
        project_id: &request.project_id,
    };
    if section.seal != ticket_review_seal(context, sealed) {
        return Ok(None);
    }
    let profile = profile_of(ctx, store, &request.project_id).await?;
    let is_signal =
        section.status == TicketTicketReviewStatus::Passed && label_signal(context, &connection, tracker(&profile));
    let is_labelled =
        request.ticket.get().is_some_and(|ticket| ticket.labels.iter().any(|label| label == REVIEW_LABEL));
    if is_signal && !is_labelled {
        return Ok(None);
    }
    let origin = Origin {
        basis: TicketReviewBasis::Ticket,
        connection_id: &connection.id,
        run_id: None,
        label_confirmed_at: is_signal.then(|| context.now()),
    };
    let shown = Shown { status: section.status, record };
    let record = review_object(ctx, context, request, reviewed, &shown, origin).await?;
    let review = put::<TicketReview>(ctx, store, record, 0.0).await?;
    store.audit(ctx, &request.project_id, "system", "ticket_review.recovered", &reviewed.id, context.now())?;
    let keys =
        LogKeys { project_id: Some(&request.project_id), request_id: Some(&request.id), ..LogKeys::default() };
    context.log("ticket_review_recovered", keys);
    Ok(Some(review.value))
}

/// The failed review of a ticket request waiting for clarification that asks the requester nothing (see
/// [`milo_caused_failure`]), which [`reopen_milo_caused_review`] withdraws; None for any other request.
pub async fn milo_caused_review(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
) -> Result<Option<TicketReview>> {
    if !needs_ticket_review(context, request) || request.state != WorkRequestState::NeedsClarification {
        return Ok(None);
    }
    let review = ticket_review_of(ctx, context, request).await?;
    Ok(review.filter(|review| milo_caused_failure(Some(review))))
}

/// Withdraws a failed review of a ticket request's content that is no verdict of the requester's (see
/// [`milo_caused_failure`]), in the caller's transaction, and puts the request back to `received` without an analysis, so
/// that its content is reviewed again without an edit once its premise is ready. The withdrawal is audited as the
/// system's `ticket_review.withdrawn`. Answers whether it reopened the review.
///
/// A request that is no ticket request, that does not wait for clarification, or whose failed review asks the requester
/// anything is left as it is. `request` is the revision as read; one that changed since is a `conflict`.
pub async fn reopen_milo_caused_review(ctx: &Ctx, context: &Context, request: &WorkRequest) -> Result<bool> {
    let store = &*context.store;
    let Some(review) = milo_caused_review(ctx, context, request).await? else { return Ok(false) };
    let review = required::<TicketReview>(ctx, store, &review.id).await?;
    let now = context.now();
    let withdrawn = review.object().clone().with("withdrawnAt", now).with("updatedAt", now);
    put::<TicketReview>(ctx, store, withdrawn, review.value.revision).await?;
    let current = required::<WorkRequest>(ctx, store, &request.id).await?;
    ensure(current.value.revision == request.revision, Code::Conflict)?;
    let record = current.object().clone();
    let record = record
        .with("state", WorkRequestState::Received.as_str())
        .with("analysis", Value::Null)
        .with("updatedAt", now);
    put::<WorkRequest>(ctx, store, record, current.value.revision).await?;
    store.audit(ctx, &request.project_id, "system", "ticket_review.withdrawn", &review.value.id, now)?;
    Ok(true)
}
