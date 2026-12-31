//! Which finished work is reviewed, and how its reviews keep up with it.

use base::Result;
use cstore::{Project, Review, ReviewKind, ReviewStatus, Run, RunKind, RunStatus, WorkRequest, WorkRequestState};
use ctx::Ctx;
use indexmap::IndexMap;
use js::string;
use jsjson::{Object, Value};
use platform::{Context, hash_text};
use records::{Entry, listed, listed_objects, object, put, required, stored_object};
use reviewtier::is_pull_task;
use store::{Kind, atomic};

use crate::evidence::{evidence_for, iteration, review_evidence_digest};
use crate::reflection::reflect;
use crate::signals::ReviewSignals;
use crate::values::{by_creation, is_text, items, or};

/// Why a queued review ended when its run ended without saying why.
const REVIEW_INCOMPLETE: &str = "리뷰 도구 또는 근거를 확인해야 합니다.";

/// A review of one session, or of the sessions of one processing iteration, oldest first.
struct Target<'a> {
    id: String,
    kind: ReviewKind,
    runs: Vec<&'a Entry<Run>>,
}

/// Whether a run with the status is done enough to review: ended, of an unconfirmed end, or waiting for a person or an
/// external result.
pub fn is_reviewable(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Completed
            | RunStatus::Failed
            | RunStatus::Cancelled
            | RunStatus::Unknown
            | RunStatus::AwaitingUser
            | RunStatus::AwaitingExternal
    )
}

/// Keeps the review targets of finished work current, for the project or every project.
///
/// A queued review whose run ended is incomplete with that run's reason. Every finished workflow run is a session target:
/// not a review, a pull request task, a benchmark replay or an improvement request, which are no request work to review.
/// The sessions of one processing iteration of a request are a workflow target once it holds a change or an unsuccessful
/// session, or its request asks a question, changed nothing or was cancelled. A target whose sessions, ontology setting
/// and signals are unchanged, or whose evidence digest is, keeps its review; otherwise its review becomes pending with
/// the new evidence, its generation moving on past an assessed one. An adopted evolution records what each later change
/// under its exact combination showed of its scenarios.
///
/// Scans are read-only until a target changes, and each change is a short transaction that checks the revisions it rests
/// on again, so reading the inventory never holds the installation's write fence against login, approvals or run
/// completion. A completed review never creates another review.
pub async fn sync_review_targets(ctx: &Ctx, context: &Context, project_id: Option<&str>) -> Result<()> {
    context.check_control(ctx).await?;
    let store = &*context.store;
    let runs = listed::<Run>(ctx, store, project_id).await?;
    for run in runs.iter().filter(|run| run.value.kind == RunKind::Review && is_reviewable(run.value.status)) {
        if let Some(review_id) = run.value.review_id.as_deref().filter(|id| !id.is_empty()) {
            end_queued_review(ctx, context, &run.value, review_id).await?;
        }
    }
    let work: Vec<&Entry<Run>> = runs.iter().filter(|run| is_request_work(&run.value)).collect();
    let signals = ReviewSignals {
        feedback: listed_objects(ctx, store, Kind::Feedback, project_id).await?,
        pulls: listed_objects(ctx, store, Kind::Pulls, project_id).await?,
    };
    let mut targets: Vec<Target<'_>> = work.iter().map(|run| session_target(run)).collect();
    targets.extend(workflow_targets(ctx, context, &work).await?);
    for target in &targets {
        sync_target(ctx, context, target, &signals).await?;
    }
    for run in work.iter().filter(|run| run.value.kind == RunKind::Change) {
        if let Some(evolution_id) = run.value.evolution_id.as_deref().filter(|id| !id.is_empty()) {
            reflect(ctx, context, run, evolution_id).await?;
        }
    }
    Ok(())
}

fn is_request_work(run: &Run) -> bool {
    run.kind != RunKind::Review
        && !is_pull_task(run.kind)
        && run.benchmark.is_none()
        && run.improvement.is_none()
        && is_reviewable(run.status)
}

fn session_target<'a>(run: &'a Entry<Run>) -> Target<'a> {
    let id = hash_text(format!("session:{}", run.value.id));
    Target { id, kind: ReviewKind::Session, runs: vec![run] }
}

/// The iterations of requests that are due for a review.
async fn workflow_targets<'a>(ctx: &Ctx, context: &Context, work: &[&'a Entry<Run>]) -> Result<Vec<Target<'a>>> {
    let mut iterations: IndexMap<String, Vec<(&'a Entry<Run>, &'a str)>> = IndexMap::new();
    for run in work {
        if let Some(request_id) = run.value.request_id.as_deref().filter(|id| !id.is_empty()) {
            iterations.entry(iteration(run)).or_default().push((run, request_id));
        }
    }
    let mut targets = Vec::new();
    for (iteration, sessions) in iterations {
        let Some((_, request_id)) = sessions.last() else { continue };
        let request = required::<WorkRequest>(ctx, &*context.store, request_id).await?.value;
        let mut runs: Vec<&Entry<Run>> = sessions.into_iter().map(|(run, _)| run).collect();
        if has_settled(&request) || runs.iter().any(|run| calls_for_review(&run.value)) {
            runs.sort_by(|a, b| by_creation(a.object(), b.object()));
            let id = hash_text(format!("workflow:{iteration}"));
            targets.push(Target { id, kind: ReviewKind::Workflow, runs });
        }
    }
    Ok(targets)
}

/// Whether the request asks a question, changed nothing or was cancelled.
fn has_settled(request: &WorkRequest) -> bool {
    use WorkRequestState::{Cancelled, NeedsClarification, NoChange};
    matches!(request.state, NeedsClarification | NoChange | Cancelled)
}

/// Whether the session is a change or did not succeed.
fn calls_for_review(run: &Run) -> bool {
    run.kind == RunKind::Change
        || matches!(run.status, RunStatus::Failed | RunStatus::Cancelled | RunStatus::Unknown)
}

/// Records a queued review whose run ended as incomplete, with the run's reason.
async fn end_queued_review(ctx: &Ctx, context: &Context, run: &Run, review_id: &str) -> Result<()> {
    let store = &*context.store;
    let is_waiting = |review: &Object| is_text(review.member("runId"), &run.id) && is_queued(review);
    if !stored_object(ctx, store, Kind::Reviews, review_id).await?.is_some_and(|review| is_waiting(&review)) {
        return Ok(());
    }
    let transaction = atomic(store, ctx, |ctx| async move {
        let current = required::<Run>(&ctx, store, &run.id).await?;
        let latest = object(&store.require(&ctx, Kind::Reviews, review_id).await?)?;
        if !is_waiting(&latest) || !is_reviewable(current.value.status) {
            return Ok(());
        }
        let revision = latest.number("revision").unwrap_or_default();
        let incomplete = latest
            .with("status", ReviewStatus::Incomplete.as_str())
            .with("reason", or(current.object().member("reason"), &REVIEW_INCOMPLETE.into()))
            .with("updatedAt", context.now());
        put::<Review>(&ctx, store, incomplete, revision).await?;
        Ok(())
    });
    transaction.await
}

fn is_queued(review: &Object) -> bool {
    is_text(review.member("status"), ReviewStatus::Queued.as_str())
}

/// Brings one target's review up to date. A queued review is left to its run.
async fn sync_target(ctx: &Ctx, context: &Context, target: &Target<'_>, signals: &ReviewSignals) -> Result<()> {
    let store = &*context.store;
    let before = stored_object(ctx, store, Kind::Reviews, &target.id).await?;
    if let Some(before) = &before
        && (is_queued(before) || is_current(ctx, context, before, target, signals).await?)
    {
        return Ok(());
    }
    let evidence = evidence_for(ctx, context, &target.id, target.kind, &target.runs, signals).await?;
    let digest = &review_evidence_digest(&evidence);
    let is_judged = |review: &Object| is_text(review.member("evidenceDigest"), digest);
    if before.is_some_and(|before| is_judged(&before)) {
        return Ok(());
    }
    let evidence = &evidence;
    let transaction = atomic(store, ctx, |ctx| async move {
        let current = stored_object(&ctx, store, Kind::Reviews, &target.id).await?;
        if current.as_ref().is_some_and(|review| is_queued(review) || is_judged(review)) {
            return Ok(());
        }
        if !rests_on_current_records(&ctx, context, target, evidence).await? {
            return Ok(());
        }
        let expected = current.as_ref().and_then(|review| review.number("revision")).unwrap_or_default();
        let next = pending_review(context, target, current.as_ref(), evidence, digest);
        put::<Review>(&ctx, store, next, expected).await?;
        Ok(())
    });
    transaction.await
}

/// Whether the target's runs and its project's ontology setting are still what the evidence was gathered from.
async fn rests_on_current_records(
    ctx: &Ctx,
    context: &Context,
    target: &Target<'_>,
    evidence: &Object,
) -> Result<bool> {
    let store = &*context.store;
    for run in &target.runs {
        let latest = required::<Run>(ctx, store, &run.value.id).await?;
        if latest.value.revision != run.value.revision {
            return Ok(false);
        }
    }
    let Some(first) = target.runs.first() else { return Ok(false) };
    let project = required::<Project>(ctx, store, &first.value.project_id).await?.value;
    Ok(evidence.bool("ontologyEnabled") == Some(project.ontology_enabled))
}

/// The target's review as it waits to be run on the evidence. Its generation moves on once the one before was assessed.
fn pending_review(
    context: &Context,
    target: &Target<'_>,
    current: Option<&Object>,
    evidence: &Object,
    digest: &str,
) -> Object {
    let project_id = target.runs.first().map_or("", |run| &run.value.project_id);
    let next = match current {
        Some(review) => review.clone(),
        None => context.entity(project_id, &target.id).object(),
    };
    let generation = current.map_or(1.0, |review| {
        review.number("generation").unwrap_or_default() + f64::from(u8::from(review.truthy("assessment")))
    });
    let missing: Vec<String> =
        items(evidence.member("missing")).iter().map(|item| string(item).into_lossy()).collect();
    let reason = missing.join(" ");
    next.with("kind", target.kind.as_str())
        .with("iterationId", evidence.member("iterationId"))
        .with("requestId", evidence.member("requestId"))
        .with("generation", generation)
        .with("evidence", evidence)
        .with("evidenceDigest", digest)
        .with("status", ReviewStatus::Pending.as_str())
        .with("reason", Value::or_null(Some(reason).filter(|reason| !reason.is_empty())))
        .with("runId", Value::Null)
        .with("requestedFromRevision", Value::Null)
        .with("assessment", Value::Null)
        .with("previousRevision", Value::or_null(current.map(|review| review.member("revision"))))
        .with("updatedAt", context.now())
}

/// Whether a review's evidence already holds exactly the target's sessions at their revisions, under the project's
/// current ontology setting, with what people said about them by now.
async fn is_current(
    ctx: &Ctx,
    context: &Context,
    review: &Object,
    target: &Target<'_>,
    signals: &ReviewSignals,
) -> Result<bool> {
    let evidence = review.member("evidence");
    let sessions = items(evidence.member("sessions"));
    let is_session = |session: &Value, run: &Run| {
        is_text(session.member("runId"), &run.id) && session.member("revision").as_number() == Some(run.revision)
    };
    let holds_runs = sessions.len() == target.runs.len()
        && sessions.iter().all(|session| target.runs.iter().any(|run| is_session(session, &run.value)));
    if !holds_runs {
        return Ok(false);
    }
    let project = required::<Project>(ctx, &*context.store, &review.text("projectId")).await?.value;
    if evidence.member("ontologyEnabled").as_bool() != Some(project.ontology_enabled) {
        return Ok(false);
    }
    let digest = signals.of_target(target.kind, &target.runs).digest;
    Ok(match digest {
        Some(digest) => is_text(evidence.member("signalDigest"), &digest),
        None => evidence.member("signalDigest").is_nullish(),
    })
}
