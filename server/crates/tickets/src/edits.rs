//! The revisions of a ticket's logical request while Milo's ticket review label gates the ticket.

use base::Result;
use cstore::{WorkRequest, WorkRequestHoldReason};
use ctx::Ctx;
use jsjson::Value;
use platform::Context;
use records::{listed, put, required};

use crate::snapshots::newest;

/// The revision of a ticket's logical request that work goes by: the newest one, leaving aside the edits recorded while
/// Milo's label gated the ticket (`unapplied`). Among revisions of the same time it is the first one given.
pub fn work_revision<'a>(group: impl IntoIterator<Item = &'a WorkRequest>) -> Option<&'a WorkRequest> {
    let applied = group.into_iter().filter(|request| request.unapplied != Some(true));
    newest(applied, |request| request.created_at)
}

/// Makes the edits recorded while Milo's label gated the ticket work input again, in the caller's transaction: the
/// newest of them becomes the ticket's work revision in place of the earlier ones, so it is reviewed. That is due once
/// the label is taken off or is no signal any more, and before a newer edit is taken in as work input. Answers whether
/// there was such an edit.
pub async fn apply_edits(ctx: &Ctx, context: &Context, group: &[&WorkRequest]) -> Result<bool> {
    let mut applied = false;
    for request in group.iter().filter(|request| request.unapplied == Some(true)) {
        let current = required::<WorkRequest>(ctx, &*context.store, &request.id).await?;
        if current.value.unapplied != Some(true) {
            continue;
        }
        let record = current.object().clone().with("unapplied", false).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, &*context.store, record, current.value.revision).await?;
        applied = true;
    }
    Ok(applied)
}

/// Releases the `review` hold of the revisions of the request's logical request, in the caller's transaction, once its
/// content passed the review that taking Milo's label off started. Each release is audited as the actor's. Holds for the
/// ticket's state stay.
pub async fn release_review_hold(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
    actor_id: &str,
) -> Result<()> {
    let store = &*context.store;
    for held in listed::<WorkRequest>(ctx, store, Some(&request.project_id)).await? {
        let is_for_review = held.value.hold.get().is_some_and(|hold| hold.reason == WorkRequestHoldReason::Review);
        if held.value.logical_key != request.logical_key || !is_for_review {
            continue;
        }
        let record = held.object().clone().with("hold", Value::Null).with("updatedAt", context.now());
        put::<WorkRequest>(ctx, store, record, held.value.revision).await?;
        store.audit(ctx, &request.project_id, actor_id, "request.released", &held.value.id, context.now())?;
    }
    Ok(())
}
