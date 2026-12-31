//! Whether a request waits for its ticket.

use base::Result;
use cstore::{TicketSnapshot, TicketStatusRecord, WorkRequest, WorkRequestOrigin, WorkRequestState};
use ctx::Ctx;
use platform::StateStore;
use records::stored;
use work_domain::tickets::{selects_tickets, state_excludes};
use workscope::ticket::{Activity, Tracker, routable, ticket_activity, written_by_milo};

use crate::settings::{profile_of, tracker};
use crate::ticket_status_id;

/// Whether a recorded ticket keeps its request's new work from starting under ticket selection, as the next re-read
/// would hold it: under named active states it is not active (a state Milo wrote counts as active), or it lacks a
/// required label. A request without a recorded ticket, such as an alarm's, is never judged by one.
pub fn ticket_keeps_waiting(
    snapshot: Option<&TicketSnapshot>,
    settings: Option<&Tracker>,
    status: Option<&TicketStatusRecord>,
) -> bool {
    let Some(snapshot) = snapshot.filter(|_| selects_tickets(settings)) else { return false };
    let state = snapshot.state.as_deref();
    let states = settings.and_then(|settings| settings.states.as_ref());
    let activity =
        if written_by_milo(state, status, states) { Activity::Active } else { ticket_activity(state, settings) };
    state_excludes(activity, settings) || !routable(&snapshot.labels, settings)
}

/// Whether a request starts no new work now: it is held, it is an edit recorded while Milo's ticket review label gated
/// the ticket, or the ticket an event last showed is already outside the adopted profile's selection, so that work does
/// not start in the time before the next re-read holds it.
///
/// A subtask carries the ticket of the request it was split from: while that request waits for its ticket, so does every
/// subtask split from it, whichever revision, and one split after the hold began.
pub async fn waits_for_ticket(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> Result<bool> {
    if request.hold.is_value() || request.unapplied == Some(true) {
        return Ok(true);
    }
    if let Some(parent_id) = split_parent_id(request)
        && let Some(parent) = stored::<WorkRequest>(ctx, store, parent_id).await?
        && parent.value.state != WorkRequestState::Cancelled
        && Box::pin(waits_for_ticket(ctx, store, &parent.value)).await?
    {
        return Ok(true);
    }
    let Some(snapshot) = request.ticket.get() else { return Ok(false) };
    let profile = profile_of(ctx, store, &request.project_id).await?;
    let settings = tracker(&profile);
    if !selects_tickets(settings) {
        return Ok(false);
    }
    let status = stored::<TicketStatusRecord>(ctx, store, &ticket_status_id(&request.logical_key)).await?;
    Ok(ticket_keeps_waiting(Some(snapshot), settings, status.as_ref().map(|status| &status.value)))
}

/// The id of the request a subtask was split from.
fn split_parent_id(request: &WorkRequest) -> Option<&str> {
    let is_subtask = request.origin.get() == Some(&WorkRequestOrigin::Subtask);
    request.parent_id.as_deref().filter(|id| is_subtask && !id.is_empty())
}
