//! What a validation judged and its project keeps, however the validation ends: under-tiers bar a rubric revision for
//! good, and unknown outcomes bind the revision's next validation.

use base::Result;
use cstore::{
    Policy, PolicyStatus, Project, Provider, Pull, PullMergeState, RemotePullState, ReviewRevision, Role,
    TierValidationRow, TierValidationRowOutcome, User,
};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, arr};
use records::{Entry, listed, put, required, stored, unique};
use review_domain::{UnderTierRecord, rubric_content};
use store::atomic;

use crate::automation::{Automation, PolicyRef};
use crate::written::{revision_object, row_object};

/// Why every open pull request is reviewed again once the active rubric revision changed.
const RUBRIC_CHANGED: &str = "등급 기준 개정이 바뀌어 다시 리뷰해야 합니다.";

/// The rubric revision a validation judges its cases with, and who asked for it.
#[derive(Clone, Copy)]
pub(crate) struct Validated<'a> {
    pub actor: &'a User,
    pub policy: &'a PolicyRef,
}

impl Automation {
    /// The project's under-tier record: every case a validation of any of its revisions judged under, and the content of
    /// each revision that recorded one.
    pub(crate) async fn under_tier_record(&self, ctx: &Ctx, project_id: &str) -> Result<UnderTierRecord> {
        let policies = listed::<Policy>(ctx, &*self.context.store, Some(project_id)).await?;
        let barred = || policies.iter().filter(|policy| policy.value.under_tier == Some(true));
        Ok(UnderTierRecord {
            cases: unique(barred().flat_map(|policy| policy.value.under_cases.iter().flatten().cloned())),
            contents: unique(barred().map(content)),
        })
    }

    /// Records the under-tier a validation of the revision just judged, with no check of what changed since it began, since
    /// the record only ever restricts the revision: it is barred, its case joins every later validation of the project, and
    /// its content never activates. While no one else wrote the revision meanwhile, the cases judged so far become its
    /// validation result.
    ///
    /// The record takes effect in the same write: an active revision that is this one (activated while the validation ran) or
    /// holds its content is paused, and every open pull request is judged again. Like an administrator's pause, a pause made
    /// here then cancels the provider merge queues Milo started on the judgments it cleared, under an administrator's
    /// authority, before the validation answers. A cancellation that fails keeps the pause and is made by the project's next
    /// pass, which cancels a queued merge whose judgment no longer stands.
    pub(crate) async fn keep_under_tier(
        &self,
        ctx: &Ctx,
        validated: Validated<'_>,
        rows: &[TierValidationRow],
        used: Option<&ReviewRevision>,
    ) -> Result<Entry<Policy>> {
        let context = &*self.context;
        let store = &*context.store;
        let Validated { actor, policy } = validated;
        let project_id = &policy.project_id;
        let recording = atomic(store, ctx, |ctx| async move {
            context.check_control(&ctx).await?;
            let current = self.kept_policy(&ctx, validated).await?.ok_or(Code::NotFound)?;
            let mut next = current.object().clone();
            if current.value.revision == policy.revision {
                next.set("validation", rows.iter().map(row_object).collect::<Value>());
                next.set("validatedReview", Value::or_null(used.map(revision_object)));
            }
            let under = rows.iter().filter(|row| row.outcome == TierValidationRowOutcome::Under);
            let earlier = current.value.under_cases.iter().flatten().cloned();
            next.set("underTier", true);
            next.set("underCases", unique(earlier.chain(under.map(|row| row.example_id.clone()))));
            next.set("updatedAt", context.now());
            let barred = put::<Policy>(&ctx, store, next, current.value.revision).await?;
            store.audit(&ctx, project_id, &actor.id, "policy.validated", &policy.id, context.now())?;
            self.pause_barred(&ctx, actor, barred).await
        });
        let (kept, has_paused) = recording.await?;
        if has_paused {
            self.stop_queued_as_administrator(ctx, actor, project_id).await;
        }
        Ok(kept)
    }

    /// Pauses, inside the write that barred a revision, the project's active revision when it is that one or holds its
    /// content, and clears every open judgment so it is made again without it. Answers the barred revision as the write
    /// leaves it, and whether an active revision was paused.
    async fn pause_barred(&self, ctx: &Ctx, actor: &User, barred: Entry<Policy>) -> Result<(Entry<Policy>, bool)> {
        let context = &*self.context;
        let store = &*context.store;
        let project_id = &barred.value.project_id;
        let barred_content = content(&barred);
        let mut paused_own = None;
        let mut has_paused = false;
        for policy in listed::<Policy>(ctx, store, Some(project_id)).await? {
            if policy.value.status != PolicyStatus::Active || content(&policy) != barred_content {
                continue;
            }
            let paused = self.set_status(ctx, &policy, PolicyStatus::Paused).await?;
            let (action, id) = ("policy.under_tier_paused", &policy.value.id);
            store.audit(ctx, project_id, &actor.id, action, id, context.now())?;
            self.invalidate(ctx, project_id).await?;
            has_paused = true;
            if policy.value.id == barred.value.id {
                paused_own = Some(paused);
            }
        }
        Ok((paused_own.unwrap_or(barred), has_paused))
    }

    /// Cancels the queued merges of the project under the actor's authority when they are an administrator, and under a
    /// current administrator's otherwise. Nothing of it fails the caller: the project's next pass does what is left.
    async fn stop_queued_as_administrator(&self, ctx: &Ctx, actor: &User, project_id: &str) {
        let context = &*self.context;
        let is_admin = matches!(context.role(ctx, &actor.id, project_id).await, Ok(Role::Admin));
        let admin = if is_admin {
            Some(actor.clone())
        } else {
            context.administrator(ctx, project_id).await.ok().flatten()
        };
        if let Some(admin) = admin {
            let _ = Box::pin(self.stop_queued(ctx, &admin, project_id, None)).await;
        }
    }

    /// Keeps the unknown outcomes of a validation that ended without its result: the revision's next validation includes
    /// every case this one judged. Cases it never judged bind nothing. Nothing is written when the revision already holds
    /// them.
    pub(crate) async fn keep_unknown(
        &self,
        ctx: &Ctx,
        validated: Validated<'_>,
        rows: &[TierValidationRow],
    ) -> Result<()> {
        if rows.iter().all(|row| row.outcome != TierValidationRowOutcome::Unknown) {
            return Ok(());
        }
        let context = &*self.context;
        let store = &*context.store;
        let Validated { actor, policy } = validated;
        let recording = atomic(store, ctx, |ctx| async move {
            context.check_control(&ctx).await?;
            let Some(current) = self.kept_policy(&ctx, validated).await? else { return Ok(()) };
            let mut cases = current.value.unknown_cases.get().cloned().unwrap_or_default();
            let judged = rows.iter().map(|row| &row.example_id).filter(|id| !cases.contains(id));
            let judged: Vec<String> = judged.cloned().collect();
            if judged.is_empty() {
                return Ok(());
            }
            cases.extend(judged);
            let next = current.object().clone().with("unknownCases", cases).with("updatedAt", context.now());
            put::<Policy>(&ctx, store, next, current.value.revision).await?;
            store.audit(&ctx, &policy.project_id, &actor.id, "policy.unknown_kept", &policy.id, context.now())
        });
        recording.await
    }

    /// The validated rubric as it is stored now; None when the project has none.
    ///
    /// Evidence a validation judged is written onto it under the store's control fence only: it never widens what the
    /// revision may do, so neither the actor's current access nor the reviewed revision matters.
    async fn kept_policy(&self, ctx: &Ctx, validated: Validated<'_>) -> Result<Option<Entry<Policy>>> {
        let asked = validated.policy;
        let policy = stored::<Policy>(ctx, &*self.context.store, &asked.id).await?;
        Ok(policy.filter(|policy| policy.value.project_id == asked.project_id))
    }

    /// Voids the judgment of every open pull request of the project, in the write that changed the active rubric revision,
    /// so each is reviewed again.
    ///
    /// On CodeCommit the judged rule of each such head is voided with it, so the next control pass holds the head until it
    /// is judged again; that pass also withdraws the provider's display of the voided tier (see [`Automation::voided`]).
    pub(crate) async fn invalidate(&self, ctx: &Ctx, project_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let has_own_rules = project.connection.provider == Provider::Codecommit;
        for pull in listed::<Pull>(ctx, store, Some(project_id)).await? {
            let remote = &pull.value.remote;
            if remote.state != RemotePullState::Open || !pull.value.tier_judgment.is_value() {
                continue;
            }
            let mut next: Object =
                pull.object().clone().with("tierJudgment", Value::Null).with("tierBasis", Value::Null);
            if has_own_rules {
                next.set("voidedRuleHeadSha", &remote.head_sha);
            }
            next.set("mergeState", PullMergeState::Blocked.as_str());
            next.set("mergeReasons", arr![RUBRIC_CHANGED]);
            next.set("updatedAt", self.context.now());
            put::<Pull>(ctx, store, next, pull.value.revision).await?;
        }
        Ok(())
    }
}

fn content(policy: &Entry<Policy>) -> String {
    rubric_content(policy.object().member("rubric"))
}
