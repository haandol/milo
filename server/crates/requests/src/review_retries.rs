//! Which analyses that ended without a result are made again, and when.

use cstore::{Baseline, BaselineStatus, Run, RunKind, RunStatus};
use domain::Code;
use workscope::ticket::retry_delay_ms;

/// Whether an analysis ended without a result only because the baseline it was admitted on is no longer the project's
/// current adopted one (`baseline_id`, with its record), as when a merge moved the branch while the analysis was queued
/// or running.
///
/// Its request still waits for analysis: the loop prepares the current version, renews or waits for an administrator's
/// adoption, and analyses the request again there. Any other ending, including a refusal on the current adopted
/// baseline, stays with the request's owner.
pub fn outdated_analysis(run: &Run, baseline_id: Option<&str>, baseline: Option<&Baseline>) -> bool {
    let refused = run.kind == RunKind::Analysis
        && run.status == RunStatus::Failed
        && run.reason.as_deref() == Some(Code::NotReady.as_str())
        && run.result_id.is_none();
    let is_current = run.baseline_id.as_deref() == baseline_id
        && baseline.is_some_and(|baseline| {
            baseline.status == BaselineStatus::Adopted
                && baseline.adopted_sha.as_deref() == Some(run.source_sha.as_str())
        });
    refused && !is_current
}

/// Whether a failed analysis of a ticket request, which is its ticket's review, is tried again: it ended on a model
/// failure, a stopped or timed-out session, a malformed answer or a verdict that could not be recorded, none of which is
/// a verdict. A caller applies it to the analyses of ticket requests only.
///
/// The loop analyses the request again at a later pass, each attempt drawing on the request's cumulative limits, which
/// admission enforces. An attempt that used them up ends the review, and so does a template error, which starts no model
/// and is the factory definition's to fix. A cancelled, held or unconfirmed end is no failure.
pub fn retried_review(run: &Run) -> bool {
    run.kind == RunKind::Analysis
        && run.status == RunStatus::Failed
        && run.stage != Code::BudgetExhausted.as_str()
        && run.stage != "template_error"
}

/// When the next attempt of a ticket request's review may start, given the runs of that request; None when its latest
/// analysis is no failure that is tried again (see [`retried_review`]).
///
/// Its latest analyses that ended in one are consecutive failures, and the next attempt waits
/// [`retry_delay_ms`] after the last of them ended, capped at the retry wait its admission fixed. The wait uses no active
/// time or round, and once the request's limits are used up admission ends the review whatever it is.
pub fn review_retry_due<'a>(runs: impl IntoIterator<Item = &'a Run>) -> Option<f64> {
    let mut analyses: Vec<&Run> = runs.into_iter().filter(|run| run.kind == RunKind::Analysis).collect();
    analyses.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
    let failures = analyses.iter().take_while(|run| retried_review(run)).count();
    let latest = analyses.first().filter(|_| failures > 0)?;
    let agent = latest.profile.factory.as_ref().and_then(|factory| factory.agent.as_ref());
    let cap = agent.and_then(|agent| agent.retry_backoff_max_ms);
    Some(latest.updated_at + retry_delay_ms(u32::try_from(failures).unwrap_or(u32::MAX), cap))
}
