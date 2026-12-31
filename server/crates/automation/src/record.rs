//! How tier processing writes what it did to a pull request into Milo's record of it.

use base::Result;
use cstore::{Operation, Pull, PullMergeState, RemotePullState};
use ctx::Ctx;
use jsjson::{Object, Value};
use records::{Entry, put, required, stored, string_list};
use review_domain::{NO_ADMINISTRATOR, RuleBasis, UNENFORCED, clears_voided_rule};
use store::atomic;

use crate::automation::Automation;

/// What else a record of a pull request decides, in its transaction.
#[derive(Clone, Copy, Default)]
pub(crate) struct Settles<'a> {
    /// The receipt of the tier write whose result the record holds. It is marked recorded, so a record that fails after the
    /// provider confirmed the write leaves the receipt to be read back.
    pub receipt: Option<&'a str>,
    /// The judgment that Milo's CodeCommit rule for the head was written for. Whether it clears the head's voided mark is
    /// decided on the record as it stands.
    pub rule: Option<&'a RuleBasis>,
}

impl Automation {
    pub(crate) async fn pull(&self, ctx: &Ctx, id: &str) -> Result<Entry<Pull>> {
        required(ctx, &*self.context.store, id).await
    }

    /// Applies the changes to Milo's record of the pull request.
    pub(crate) async fn record(&self, ctx: &Ctx, id: &str, changes: Object) -> Result<()> {
        self.record_settling(ctx, id, changes, Settles::default()).await
    }

    /// Applies the changes to Milo's record of the pull request, with what else they settle.
    ///
    /// Merge reasons written here keep the reason that the head has no provider enforcement and the reason that no
    /// administrator may merge or land it, where the record shows them; neither is kept once the pull request is no longer
    /// open. Changes that change nothing write nothing.
    pub(crate) async fn record_settling(
        &self,
        ctx: &Ctx,
        id: &str,
        changes: Object,
        settles: Settles<'_>,
    ) -> Result<()> {
        #[cfg(test)]
        self.seams.record_fault(&changes)?;
        let changes = &changes;
        let store = &*self.context.store;
        let recording = atomic(store, ctx, |ctx| async move {
            let current = self.pull(&ctx, id).await?;
            let next = changed(&current, changes, settles.rule);
            if next.to_json() != current.object().to_json() {
                let next = next.with("updatedAt", self.context.now());
                put::<Pull>(&ctx, store, next, current.value.revision).await?;
            }
            let Some(receipt) = settles.receipt else { return Ok(()) };
            let operation = stored::<Operation>(&ctx, store, receipt).await?;
            if let Some(operation) = operation.filter(|operation| operation.value.unrecorded == Some(true)) {
                let recorded = operation.object().clone().with("unrecorded", false);
                put::<Operation>(&ctx, store, recorded, operation.value.revision).await?;
            }
            Ok(())
        });
        recording.await
    }
}

fn changed(current: &Entry<Pull>, changes: &Object, rule: Option<&RuleBasis>) -> Object {
    let mut next = current.object().clone();
    next.extend(changes.iter());
    if rule.is_some_and(|rule| clears_voided_rule(&current.value, rule)) {
        next.set("voidedRuleHeadSha", Value::Null);
    }
    if current.value.remote.state != RemotePullState::Open {
        return next;
    }
    let mut reasons = string_list(next.member("mergeReasons"));
    if changes.has("mergeReasons") {
        for kept in [UNENFORCED, NO_ADMINISTRATOR] {
            let is_shown = current.value.merge_reasons.iter().any(|reason| reason == kept);
            if is_shown && reasons.iter().all(|reason| reason != kept) {
                reasons.push(kept.to_owned());
            }
        }
        next.set("mergeReasons", &reasons[..]);
    }
    if reasons.iter().any(|reason| reason == NO_ADMINISTRATOR) {
        next.set("mergeState", PullMergeState::Blocked.as_str());
    }
    next
}
