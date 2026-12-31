//! The factory canary request, and ending a request with everything split or discovered from it.

use std::collections::HashSet;

use base::Result;
use cstore::{Role, Run, WorkRequest, WorkRequestCanaryOutcome, WorkRequestState};
use ctx::Ctx;
use jsjson::{Value, obj};
use platform::{Context, ensure_active, hash_text};
use records::{Entry, listed, put};

use crate::new_requests::direct_source;
use crate::project_work::is_ended;
use crate::requests::Requests;
use crate::split_ends::stop_runs;

/// The factory canary request of one UTC day.
#[derive(Clone, Debug, PartialEq)]
pub struct CanaryInput {
    /// The day, as `YYYY-MM-DD`.
    pub day: String,
    pub title: String,
    pub body: String,
    /// When it is judged at the latest.
    pub deadline: f64,
}

/// The logical key of the canary request of the day in the project: one request per day, whoever administers the
/// project when it is made.
fn canary_key(project_id: &str, day: &str) -> String {
    hash_text(format!("{project_id}:canary:{day}"))
}

impl Requests {
    /// Records the factory canary request of the day in the project as the first revision of that day's logical
    /// request: a direct request with the given title and body, its requester the actor, who needs current
    /// administrator access to the active project. It is analysed and worked like any direct request, and carries its
    /// day and deadline, running until judged.
    ///
    /// Answers the request and whether this call recorded it: a day that already has its request answers that one, and
    /// nothing is audited.
    pub async fn create_canary(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &CanaryInput,
    ) -> Result<(Entry<WorkRequest>, bool)> {
        let context = &*self.context;
        let logical_key = &canary_key(project_id, &input.day);
        let created =
            context.write_once(ctx, actor_id, project_id, "canary.created", logical_key, |ctx| async move {
                let ctx = &ctx;
                let project = context.project(ctx, actor_id, project_id, Role::Admin).await?;
                ensure_active(&project)?;
                let requests: Vec<Entry<WorkRequest>> = listed(ctx, &*context.store, Some(project_id)).await?;
                if let Some(made) = requests.into_iter().find(|request| request.value.logical_key == *logical_key) {
                    return Ok((made, false));
                }
                let redactor = context.store.redactor(ctx, project_id).await?;
                let canary = obj! {
                    "day" => &input.day,
                    "deadline" => input.deadline,
                    "outcome" => WorkRequestCanaryOutcome::Running.as_str(),
                    "judgedAt" => Value::Null,
                    "cleanedAt" => Value::Null,
                };
                let record = context
                    .new_entity(project_id)?
                    .object()
                    .with("title", redactor.redact(&input.title))
                    .with("body", redactor.redact(&input.body))
                    .with("initiatorId", actor_id)
                    .with("assigneeId", Value::Null)
                    .with("logicalKey", logical_key)
                    .with("predecessorId", Value::Null)
                    .with("source", direct_source(logical_key, "1"))
                    .with("state", WorkRequestState::Received.as_str())
                    .with("analysis", Value::Null)
                    .with("decisionIds", Value::Array(Vec::new()))
                    .with("canary", canary);
                Ok((put(ctx, &*context.store, record, 0.0).await?, true))
            });
        created.await
    }
}

/// Ends a request together with the requests split or discovered from it, as a terminal ticket ends its work: each of
/// them that has not ended is cancelled, their unfinished runs receive stop intent, and an ended one is left as it is.
/// Runs in the caller's transaction.
pub async fn end_work(ctx: &Ctx, context: &Context, request: &WorkRequest) -> Result<()> {
    let store = &*context.store;
    let requests: Vec<Entry<WorkRequest>> = listed(ctx, store, Some(&request.project_id)).await?;
    let is_ending = |other: &WorkRequest| other.id == request.id || other.parent_id.as_deref() == Some(&request.id);
    let mut ending = HashSet::new();
    for item in requests.iter().filter(|item| is_ending(&item.value)) {
        if !is_ended(item.value.state) {
            let record = item
                .object()
                .clone()
                .with("state", WorkRequestState::Cancelled.as_str())
                .with("hold", Value::Null)
                .with("updatedAt", context.now());
            put::<WorkRequest>(ctx, store, record, item.value.revision).await?;
        }
        ending.insert(item.value.id.as_str());
    }
    let runs: Vec<Entry<Run>> = listed(ctx, store, Some(&request.project_id)).await?;
    stop_runs(ctx, context, &runs, &ending).await?;
    Ok(())
}
