//! What people record on a bundle before and after it is activated.

use std::collections::HashSet;

use base::Result;
use cstore::{Evolution, EvolutionStatus, Review, Run};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Value, obj};
use loop_records::owned;
use platform::ensure_active;
use records::input::{bounded_text, positive_integer, strict_object};
use records::{Entry, put, required};

use crate::Evolutions;

/// Why a bundle a person rejected ended.
const REJECTED_REASON: &str = "검토한 사람이 거절했습니다.";

/// The most characters (code points) the description of human rework has.
const REWORK_DESCRIPTION_MAX: usize = 4_000;

impl Evolutions {
    /// Records the actor's confirmation of the bundle targets named, bound to the bundle revision they saw and to each
    /// target's exact content; it adopts nothing by itself. The input is `{revision, targetIds}`.
    ///
    /// Each target needs its own owner on an active project, and what the bundle was prepared from must still hold. A new
    /// confirmation of a target replaces the earlier one.
    pub async fn confirm(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let input = strict_object(input, &["revision", "targetIds"])?;
        let revision = positive_integer(input, "revision")?;
        let named = input.array("targetIds").filter(|ids| !ids.is_empty()).ok_or(Code::InvalidInput)?;
        let named: Option<Vec<&JsStr>> = named.iter().map(Value::as_js).collect();
        let named = &named.ok_or(Code::InvalidInput)?;
        let context = &*self.context;
        let store = &*context.store;
        let confirmed = context.write(ctx, actor_id, project_id, "evolution.confirmed", id, |ctx| async move {
            let ctx = &ctx;
            let bundle = owned::<Evolution>(ctx, store, project_id, id).await?;
            let is_current = bundle.value.revision == revision && bundle.value.status == EvolutionStatus::Proposed;
            ensure(is_current, Code::Conflict)?;
            let distinct: HashSet<&JsStr> = named.iter().copied().collect();
            ensure(distinct.len() == named.len(), Code::InvalidInput)?;
            self.ensure_basis_holds(ctx, &bundle.value).await?;
            self.ensure_request_open(ctx, &bundle.value).await?;
            let mut confirmations = Vec::new();
            for target_id in named {
                let target = bundle.value.targets.iter().find(|target| **target_id == *target.id);
                let target = target.ok_or(Code::InvalidInput)?;
                let owned = self.target_owner(ctx, actor_id, &bundle.value, target).await?;
                ensure_active(&owned)?;
                self.ports.review.exact_target(ctx, project_id, target).await?;
                confirmations.push(obj! {
                    "targetId" => &target.id,
                    "digest" => &target.digest,
                    "actorId" => actor_id,
                    "at" => context.now(),
                });
            }
            let is_replaced = |approval: &Value| {
                approval.member("targetId").as_js().is_some_and(|target_id| distinct.contains(target_id))
            };
            let approvals = bundle.object().array("approvals").unwrap_or_default().iter();
            let approvals = approvals.filter(|approval| !is_replaced(approval)).cloned();
            let approvals: Value = approvals.chain(confirmations.into_iter().map(Value::from)).collect();
            let record = bundle.object().clone().with("approvals", approvals).with("updatedAt", context.now());
            put::<Evolution>(ctx, store, record, revision).await
        });
        confirmed.await
    }

    /// Ends a proposed bundle at the revision the owner of its review's work saw.
    pub async fn reject(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Evolution>> {
        let context = &*self.context;
        let store = &*context.store;
        let rejected = context.write(ctx, actor_id, project_id, "evolution.rejected", id, |ctx| async move {
            let ctx = &ctx;
            let bundle = owned::<Evolution>(ctx, store, project_id, id).await?;
            self.review_owner(ctx, actor_id, &bundle.value).await?;
            let is_current = bundle.value.revision == revision && bundle.value.status == EvolutionStatus::Proposed;
            ensure(is_current, Code::Conflict)?;
            let rejection = obj! { "actorId" => actor_id, "reason" => REJECTED_REASON, "at" => context.now() };
            let record = bundle
                .object()
                .clone()
                .with("status", EvolutionStatus::Rejected.as_str())
                .with("rejection", rejection)
                .with("updatedAt", context.now());
            put::<Evolution>(ctx, store, record, revision).await
        });
        rejected.await
    }

    /// Records the human rework that the owner of the review's work observed on a run of the bundle or of its review's
    /// sessions: an explicit observation, never taken as none because nobody reported any. The input is
    /// `{revision, runId, description}`; the description is kept with the project's secrets redacted.
    pub async fn rework(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let input = strict_object(input, &["revision", "runId", "description"])?;
        let revision = positive_integer(input, "revision")?;
        let run_id = &input.string("runId").ok_or(Code::InvalidInput)?.well_formed();
        let description = bounded_text(input.string("description"), 1, REWORK_DESCRIPTION_MAX)?;
        let context = &*self.context;
        let store = &*context.store;
        let action = "evolution.rework_recorded";
        let recorded = context.write(ctx, actor_id, project_id, action, id, |ctx| async move {
            let ctx = &ctx;
            let bundle = owned::<Evolution>(ctx, store, project_id, id).await?;
            self.review_owner(ctx, actor_id, &bundle.value).await?;
            ensure(bundle.value.revision == revision, Code::Conflict)?;
            let run = required::<Run>(ctx, store, run_id).await?.value;
            ensure(run.project_id == project_id, Code::NotFound)?;
            if run.evolution_id.as_deref() != Some(id) {
                let review = required::<Review>(ctx, store, &bundle.value.review_id).await?.value;
                let is_reviewed = review.evidence.sessions.iter().any(|session| session.run_id == run.id);
                ensure(is_reviewed, Code::NotFound)?;
            }
            let description = store.redact(ctx, project_id, &description.well_formed()).await?;
            let rework = obj! {
                "actorId" => actor_id,
                "runId" => &run.id,
                "description" => description,
                "at" => context.now(),
            };
            let recorded = bundle.object().array("humanRework").unwrap_or_default().iter().cloned();
            let recorded: Value = recorded.chain([rework.into()]).collect();
            let record = bundle.object().clone().with("humanRework", recorded).with("updatedAt", context.now());
            put::<Evolution>(ctx, store, record, revision).await
        });
        recorded.await
    }
}
