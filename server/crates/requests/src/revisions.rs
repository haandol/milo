//! The input revisions of a logical request, and what a newer revision of its parent means for a subtask.

use std::collections::HashSet;

use base::Result;
use cstore::{WorkRequest, WorkRequestOrigin, WorkRequestState};
use ctx::Ctx;
use platform::StateStore;
use records::{Entry, listed, stored};

/// The question a started subtask receives when a newer revision of its parent changed the split.
pub(crate) const PARENT_REVISED: &str =
    "상위 요청의 새 입력 개정이 분해를 다시 정했습니다. 이 하위 작업을 계속할지 담당자가 확인해야 합니다.";

/// The newer input revision that replaces the request within the same logical request: a later ticket revision or a
/// recorded clarification answer; None while the request is the latest one.
///
/// A replaced revision stays readable history, but it no longer starts analysis, decision drafting or code work,
/// admitted work starts no further repair round and no model after waiting for a worker, and its pull requests are not
/// merged automatically; only the model call already in progress keeps its input. An edit recorded while Milo's ticket
/// review label gated the ticket (an unapplied revision) replaces nothing until it is applied.
pub async fn successor_revision(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
) -> Result<Option<Entry<WorkRequest>>> {
    let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(&request.project_id)).await?;
    Ok(requests.into_iter().find(|other| replaces(&other.value, &request.id)))
}

/// Whether the revision replaces the one with the id.
pub(crate) fn replaces(revision: &WorkRequest, id: &str) -> bool {
    !is_unapplied(revision) && revision.predecessor_id.as_deref() == Some(id)
}

/// Whether the revision is an edit not applied yet, which replaces nothing.
fn is_unapplied(revision: &WorkRequest) -> bool {
    revision.unapplied == Some(true)
}

/// The ids of the revisions among the requests that a newer one replaced (see [`successor_revision`]).
pub fn replaced_revisions<'a>(requests: impl IntoIterator<Item = &'a WorkRequest>) -> HashSet<&'a str> {
    let applied = requests.into_iter().filter(|request| !is_unapplied(request));
    applied.filter_map(|request| request.predecessor_id.as_deref()).collect()
}

/// Whether the request was split from a parent.
pub(crate) fn is_subtask(request: &WorkRequest) -> bool {
    request.origin.get() == Some(&WorkRequestOrigin::Subtask)
}

/// The parent of a subtask; None for any other request.
pub(crate) fn split_parent_id(request: &WorkRequest) -> Option<&str> {
    request.parent_id.as_deref().filter(|_| is_subtask(request))
}

/// Whether the request is held: by a hold of its own, or by that of the request it was split from. A cancelled one is not,
/// whatever its record keeps, since nothing of it waits for its ticket.
pub async fn is_held(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> Result<bool> {
    if request.state == WorkRequestState::Cancelled {
        return Ok(false);
    }
    if request.hold.is_value() {
        return Ok(true);
    }
    let Some(parent_id) = split_parent_id(request) else { return Ok(false) };
    match stored::<WorkRequest>(ctx, store, parent_id).await? {
        Some(parent) => Box::pin(is_held(ctx, store, &parent.value)).await,
        None => Ok(false),
    }
}

/// Whether the logical request of the revision asks for no change any more: its newest input revision was cancelled, or
/// ended as needing none. A change made for an earlier revision is then not published.
pub async fn wants_no_change(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> Result<bool> {
    let is_over = |state| matches!(state, WorkRequestState::Cancelled | WorkRequestState::NoChange);
    if is_over(request.state) {
        return Ok(true);
    }
    let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(&request.project_id)).await?;
    Ok(newest_revision(&request.id, &requests).is_some_and(|newest| is_over(newest.state)))
}

/// Whether the request is a subtask whose parent revision was replaced by a newer input revision. Its fixed request and
/// split are then no longer the parent's: like a replaced revision of its own, it starts no further work until the newer
/// parent revision's analysis carried it over, started it afresh or stopped it.
pub async fn parent_revision_replaced(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> Result<bool> {
    let Some(parent_id) = split_parent_id(request) else { return Ok(false) };
    let Some(parent) = stored::<WorkRequest>(ctx, store, parent_id).await? else { return Ok(false) };
    Ok(successor_revision(ctx, store, &parent.value).await?.is_some())
}

/// Whether a subtask's delivered change rests on a parent revision its owner has not confirmed: the parent revision was
/// replaced, or a newer one changed its split and the owner has not yet answered or analysed it again. Milo does not
/// merge such a change automatically.
pub async fn parent_revision_unconfirmed(ctx: &Ctx, store: &dyn StateStore, request: &WorkRequest) -> Result<bool> {
    if awaits_parent_confirmation(request) {
        return Ok(true);
    }
    parent_revision_replaced(ctx, store, request).await
}

/// Whether the subtask waits for its owner to confirm that a newer revision of its parent changed its split.
fn awaits_parent_confirmation(request: &WorkRequest) -> bool {
    let questions = request.analysis.iter().flat_map(|analysis| &analysis.uncertainties);
    is_subtask(request)
        && request.state == WorkRequestState::NeedsClarification
        && questions.into_iter().any(|question| question == PARENT_REVISED)
}

/// Whether the request is a started subtask that the newest revision of its parent no longer has: it waits for its
/// owner's confirmation of a parent revision, its parent revision was replaced, and the newest one was analysed without
/// moving it there. The owner's answer continues it as its own work, outside the replaced split.
///
/// While the newest parent revision is not analysed yet, nothing has dropped it: an answer keeps it in its split, and
/// that analysis carries it over, starts it afresh or sends it to its owner again.
pub(crate) async fn dropped_by_parent_revision(
    ctx: &Ctx,
    store: &dyn StateStore,
    request: &WorkRequest,
) -> Result<bool> {
    let Some(parent_id) = split_parent_id(request).filter(|_| awaits_parent_confirmation(request)) else {
        return Ok(false);
    };
    let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(&request.project_id)).await?;
    let newest = newest_revision(parent_id, &requests);
    Ok(newest.is_some_and(|newest| newest.id != parent_id && newest.analysis.is_some()))
}

/// The revision no other one replaced, starting from the one with the id; None when that one is not among the requests.
fn newest_revision<'a>(id: &str, requests: &'a [Entry<WorkRequest>]) -> Option<&'a WorkRequest> {
    let mut newest = &requests.iter().find(|request| request.value.id == id)?.value;
    // Revisions that name each other end the walk.
    let mut seen = HashSet::new();
    while seen.insert(newest.id.as_str()) {
        let Some(next) = requests.iter().find(|request| replaces(&request.value, &newest.id)) else { break };
        newest = &next.value;
    }
    Some(newest)
}
