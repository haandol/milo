//! How a period evaluates the requests that ended in it.

use std::collections::HashSet;

use base::Result;
use cstore::{Cause, EvaluationCase, PatternPeriod, Review, ReviewFinding, ReviewKind, ReviewStatus, Run, RunKind};
use ctx::Ctx;
use domain::Failure;
use factory_loop_domain::ACTIVE_STATUSES;
use js::sort_utf16;
use jsjson::{Object, Value, obj};
use records::{Entry, listed, put, required};
use store::atomic;

use crate::PatternPeriods;

/// Why a review did not start, when the refusal is not Milo's own.
const NOT_STARTED_REASON: &str = "리뷰를 시작하지 못했습니다.";

/// What one pass over a period's requests did.
struct Pass {
    /// The revision of each review the period asked for, by its id.
    asked: Object,
    evaluated: Vec<String>,
    /// Why each review that this pass could not start did not.
    refused: Vec<(String, String)>,
}

impl PatternPeriods {
    /// Runs the next review of each ended request that has not run yet, one at a time per request since a request's reviews
    /// share its writer. Answers whether the period still has reviews waiting, running or left to run.
    ///
    /// A review that cannot start is recorded with Milo's own refusal, or for any other failure with a reason that keeps its
    /// detail out.
    pub(crate) async fn evaluate(
        &self,
        ctx: &Ctx,
        administrator_id: &str,
        project_id: &str,
        period: &Entry<PatternPeriod>,
    ) -> Result<bool> {
        let store = &*self.context.store;
        let reviews = listed::<Review>(ctx, store, Some(project_id)).await?;
        let runs = listed::<Run>(ctx, store, Some(project_id)).await?;
        let mut pass = Pass {
            asked: period.object().object("evaluatedRevisions").cloned().unwrap_or_default(),
            evaluated: period.value.evaluated.clone(),
            refused: Vec::new(),
        };
        let (mut is_open, mut has_changed) = (false, false);
        for request_id in &period.value.request_ids {
            let is_own = |review: &&Review| {
                review.kind != ReviewKind::Pattern && review.request_id.as_ref() == Some(request_id)
            };
            let own: Vec<&Review> = reviews.iter().map(|review| &review.value).filter(is_own).collect();
            if runs.iter().any(|run| is_reviewing(&run.value, request_id, &own)) {
                is_open = true;
                continue;
            }
            // A pending review that was not asked for yet, or was revised since, is evaluated (again).
            let is_next = |review: &&&Review| {
                review.status == ReviewStatus::Pending
                    && !period.value.unevaluated.contains(&review.id)
                    && pass.asked.number(&*review.id).is_none_or(|asked| review.revision > asked)
            };
            let Some(next) = own.iter().find(is_next) else { continue };
            (is_open, has_changed) = (true, true);
            let requested =
                self.evolutions.request_review(ctx, administrator_id, project_id, &next.id, next.revision).await;
            match requested {
                Ok(_) => {
                    pass.asked.set(&*next.id, next.revision);
                    if !pass.evaluated.contains(&next.id) {
                        pass.evaluated.push(next.id.clone());
                    }
                }
                Err(error) => {
                    let own_refusal = error.find::<Failure>().map(Failure::to_string);
                    let reason = own_refusal.unwrap_or_else(|| NOT_STARTED_REASON.to_owned());
                    pass.refused.push((next.id.clone(), reason));
                }
            }
        }
        if has_changed {
            self.record_pass(ctx, &period.value.id, &pass).await?;
        }
        Ok(is_open)
    }

    async fn record_pass(&self, ctx: &Ctx, period_id: &str, pass: &Pass) -> Result<()> {
        let store = &*self.context.store;
        let recorded = atomic(store, ctx, |ctx| async move {
            let current = required::<PatternPeriod>(&ctx, store, period_id).await?;
            let stored = current.object();
            let mut unevaluated = stored.array("unevaluated").unwrap_or_default().to_vec();
            unevaluated.extend(pass.refused.iter().map(|(id, _)| id.into()));
            let earlier = stored.object("unevaluatedReasons").cloned().unwrap_or_default();
            let reasons = pass.refused.iter().fold(earlier, |reasons, (id, reason)| reasons.with(&**id, reason));
            let record = stored
                .clone()
                .with("evaluated", pass.evaluated.as_slice())
                .with("unevaluated", unevaluated)
                .with("unevaluatedReasons", reasons)
                .with("evaluatedRevisions", &pass.asked)
                .with("updatedAt", self.context.now());
            put::<PatternPeriod>(&ctx, store, record, current.value.revision).await?;
            Ok(())
        });
        recorded.await
    }

    /// The findings of request reviews that call an evaluation inaccurate and that no other period sent yet, each with the
    /// kept evaluation cases of its request that it concerns: those of the scenarios it names, or all of them when it names
    /// none.
    ///
    /// They wait for the administrator's review of the evaluation cases and never become a batch's point or a
    /// business-model candidate.
    pub(crate) async fn evaluation_reviews(&self, ctx: &Ctx, project_id: &str, period_id: &str) -> Result<Value> {
        let store = &*self.context.store;
        let project = Some(project_id);
        let periods = listed::<PatternPeriod>(ctx, store, project).await?;
        let others = periods.iter().map(|period| &period.value).filter(|period| period.id != period_id);
        let sent: HashSet<(&str, &str)> = others
            .flat_map(|period| period.evaluation_reviews.iter().flatten())
            .map(|sent| (sent.review_id.as_str(), sent.finding_id.as_str()))
            .collect();
        let cases = listed::<EvaluationCase>(ctx, store, project).await?;
        let reviews = listed::<Review>(ctx, store, project).await?;
        let mut found = Vec::new();
        for review in reviews.iter().map(|review| &review.value).filter(|review| review.kind != ReviewKind::Pattern)
        {
            let request_id = review.request_id.as_deref().filter(|id| !id.is_empty());
            let Some((request_id, assessment)) = request_id.zip(review.assessment.as_ref()) else { continue };
            let is_new = |finding: &&ReviewFinding| {
                finding.cause == Some(Cause::EvaluationInaccurate) && !sent.contains(&(&*review.id, &*finding.id))
            };
            for finding in assessment.findings.iter().filter(is_new) {
                found.push(obj! {
                    "reviewId" => &review.id,
                    "findingId" => &finding.id,
                    "requestId" => request_id,
                    "summary" => &finding.summary,
                    "scenarioIds" => finding.scenario_ids.as_slice(),
                    "caseIds" => concerned_cases(&cases, request_id, finding),
                });
            }
        }
        Ok(found.into())
    }
}

/// Whether the run reviews the request, or one of its reviews, and still waits or runs.
fn is_reviewing(run: &Run, request_id: &str, reviews: &[&Review]) -> bool {
    let is_of_request = run.request_id.as_deref() == Some(request_id)
        || reviews.iter().any(|review| run.review_id.as_ref() == Some(&review.id));
    run.kind == RunKind::Review && ACTIVE_STATUSES.contains(&run.status) && is_of_request
}

/// The ids of the request's kept evaluation cases that the finding concerns, in UTF-16 order.
fn concerned_cases(cases: &[Entry<EvaluationCase>], request_id: &str, finding: &ReviewFinding) -> Vec<String> {
    let concerned = cases.iter().map(|case| &case.value).filter(|case| {
        case.request_id == request_id
            && (finding.scenario_ids.is_empty() || finding.scenario_ids.contains(&case.scenario.id))
    });
    let mut ids: Vec<String> = concerned.map(|case| case.id.clone()).collect();
    sort_utf16(&mut ids);
    ids
}
