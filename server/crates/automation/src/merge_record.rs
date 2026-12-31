//! Milo's record of who merged a pull request, and against which approvals.

use base::Result;
use cstore::{
    Operation, OperationKind, OperationState, Project, Pull, PullMergedByBy, PullTierJudgment, RemotePullState,
};
use ctx::Ctx;
use jsjson::{Value, obj};
use projects::may_have_applied;
use records::required;
use rules::approval;

use crate::automation::Automation;
use crate::display::judged;
use crate::merge_queue::is_sent_merge;

impl Automation {
    /// Records who merged a pull request Milo observed merged: Milo when its own merge admission was sent, a person
    /// otherwise. Recorded once.
    ///
    /// A person's merge is recorded with the qualified approvals of the merged head counted against what its current judgment
    /// required, so a merge before the tier's approvals stays visible as such; an unreadable count is recorded as unknown.
    pub async fn record_merge(&self, ctx: &Ctx, id: &str) -> Result<()> {
        let pull = self.pull(ctx, id).await?.value;
        if pull.remote.state != RemotePullState::Merged || pull.merged_by.is_value() {
            return Ok(());
        }
        let operations = self.operations_on(ctx, &pull.project_id, id).await?;
        let operations: Vec<Operation> = operations.into_iter().map(|operation| operation.value).collect();
        let is_cancelled = operations.iter().any(|operation| {
            operation.kind == OperationKind::CancelMerge && operation.state == OperationState::Confirmed
        });
        // Milo merged when one of its sent merges may have landed. One an administrator settled as not applied did not.
        let is_milos = operations.iter().any(|operation| may_have_merged(operation, is_cancelled));
        let by = if is_milos { PullMergedByBy::Milo } else { PullMergedByBy::Person };
        let judgment = judged(&pull).filter(|judgment| judgment.head_sha == pull.remote.head_sha);
        let approved = match judgment {
            Some(judgment) => self.approved(ctx, &pull, judgment, by).await,
            None => None,
        };
        let merged_by = obj! {
            "by" => by.as_str(),
            "required" => Value::or_null(judgment.map(|judgment| needed(&pull, judgment))),
            "approved" => Value::or_null(approved.map(|approved| approved as f64)),
        };
        self.record(ctx, id, obj! { "mergedBy" => merged_by }).await
    }

    /// How many qualified people approved the merged head: those Milo merged with, or for a person's merge those a count
    /// finds now. None when it is not known; the merge itself is a fact.
    async fn approved(
        &self,
        ctx: &Ctx,
        pull: &Pull,
        judgment: &PullTierJudgment,
        by: PullMergedByBy,
    ) -> Option<usize> {
        if by == PullMergedByBy::Milo {
            let count = pull.approvals.get().filter(|count| count.head_sha == pull.remote.head_sha)?;
            return Some(count.approvers.len());
        }
        let project = required::<Project>(ctx, &*self.context.store, &pull.project_id).await.ok()?;
        let count = self.count(ctx, &project.value, pull, needed(pull, judgment)).await.ok()?;
        Some(count.approvers.len())
    }
}

fn needed(pull: &Pull, judgment: &PullTierJudgment) -> f64 {
    approval::required(judgment.required_approvals, &pull.remote)
}

/// Whether the operation is a merge of Milo's that may have landed: an unclear one, one confirmed merged, or one confirmed
/// queued whose queue Milo never cancelled.
fn may_have_merged(operation: &Operation, is_cancelled: bool) -> bool {
    if !is_sent_merge(operation) || !may_have_applied(operation) {
        return false;
    }
    if operation.state != OperationState::Confirmed {
        return true;
    }
    match jsjson::parse(operation.result.as_deref().unwrap_or("null")) {
        Err(_) => true,
        Ok(remote) => {
            let is_merged = remote.member("state").as_js().is_some_and(|state| *state == *"merged");
            is_merged || (remote.member("mergeQueued").as_bool() == Some(true) && !is_cancelled)
        }
    }
}
