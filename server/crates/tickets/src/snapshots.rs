//! What a request keeps of its ticket.

use base::Result;
use cstore::{TicketSnapshot, WorkRequest};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use platform::Context;
use records::{Entry, listed};
use work_domain::tickets::same_ticket;

/// The snapshot as a request records it.
fn snapshot_object(snapshot: &TicketSnapshot) -> Object {
    obj! {
        "identifier" => Value::or_null(snapshot.identifier.as_ref()),
        "state" => Value::or_null(snapshot.state.as_ref()),
        "labels" => &*snapshot.labels,
        "priority" => Value::or_null(snapshot.priority),
        "createdAt" => Value::or_null(snapshot.created_at),
        "observedAt" => snapshot.observed_at,
    }
}

/// The record with the ticket as last seen.
pub(crate) fn with_ticket(record: Object, snapshot: &TicketSnapshot) -> Object {
    record.with("ticket", snapshot_object(snapshot))
}

/// The request's record with its ticket as last seen; None when it shows that ticket already.
pub(crate) fn newly_observed(request: &Entry<WorkRequest>, snapshot: Option<&TicketSnapshot>) -> Option<Object> {
    let snapshot = snapshot.filter(|snapshot| !same_ticket(request.value.ticket.get(), Some(snapshot)))?;
    Some(with_ticket(request.object().clone(), snapshot))
}

/// The ticket's readable key, from the first of its requests that recorded one.
pub(crate) fn identifier_of<'a>(requests: impl IntoIterator<Item = &'a WorkRequest>) -> Option<&'a str> {
    let mut identifiers = requests.into_iter().filter_map(|request| request.ticket.get()?.identifier.as_deref());
    identifiers.find(|identifier| !identifier.is_empty())
}

/// The item of the greatest time, the first one given among items of the same time.
pub(crate) fn newest<T>(items: impl IntoIterator<Item = T>, at: impl Fn(&T) -> f64) -> Option<T> {
    items.into_iter().reduce(|newest, item| if at(&item) > at(&newest) { item } else { newest })
}

/// The project's requests of the logical key, in the store's order.
pub(crate) async fn requests_of(
    ctx: &Ctx,
    context: &Context,
    project_id: &str,
    logical_key: &str,
) -> Result<Vec<Entry<WorkRequest>>> {
    let mut requests = listed::<WorkRequest>(ctx, &*context.store, Some(project_id)).await?;
    requests.retain(|request| request.value.logical_key == logical_key);
    Ok(requests)
}
