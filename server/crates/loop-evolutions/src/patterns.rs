//! The failure causes that recur across the requests of a project.

use std::collections::HashSet;

use base::Result;
use cstore::{
    Cause, PatternEvidenceFinding, PatternPeriodExcluded, Review, ReviewAssessment, ReviewKind, Role, WorkRequest,
};
use ctx::Ctx;
use factory_loop_domain::{HELD_BY_BATCH, HELD_BY_PATTERN, HELD_FOR_ADMINISTRATOR, exclusion_reason};
use indexmap::IndexMap;
use js::sort_utf16;
use jsjson::{Object, Value, obj};
use loop_records::{Holder, improvement_progress};
use platform::hash;
use records::{listed, stored};
use rules::cause::PATTERN_MIN_REQUESTS;

use crate::Evolutions;

/// One execution-method cause and the findings of it that no improvement holds.
#[derive(Clone, Debug, PartialEq)]
pub struct PatternGroup {
    pub cause: Cause,
    /// How many distinct logical requests found it.
    pub requests: usize,
    pub findings: Vec<PatternEvidenceFinding>,
}

impl PatternGroup {
    /// Whether the cause recurred often enough for a pattern review.
    pub fn is_ready(&self) -> bool {
        self.requests >= PATTERN_MIN_REQUESTS
    }

    /// The group as the API answers it.
    pub fn object(&self) -> Object {
        obj! {
            "cause" => self.cause.as_str(),
            "requests" => self.requests,
            "ready" => self.is_ready(),
            "findings" => finding_objects(&self.findings),
        }
    }
}

/// The pattern groups of a project and every request review's finding left out of them, with why.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PatternFindings {
    /// In the order their cause was first found.
    pub groups: Vec<PatternGroup>,
    pub excluded: Vec<PatternPeriodExcluded>,
}

impl PatternFindings {
    /// The findings as the API answers them.
    pub fn object(&self) -> Object {
        obj! {
            "groups" => self.groups.iter().map(PatternGroup::object).collect::<Value>(),
            "excluded" => self.excluded.iter().map(excluded_finding_object).collect::<Value>(),
        }
    }
}

/// Findings of a pattern as evidence and answers hold them.
pub(crate) fn finding_objects<'a>(findings: impl IntoIterator<Item = &'a PatternEvidenceFinding>) -> Value {
    let object = |finding: &PatternEvidenceFinding| {
        obj! {
            "reviewId" => &finding.review_id,
            "findingId" => &finding.finding_id,
            "requestId" => &finding.request_id,
            "cause" => finding.cause.as_str(),
            "summary" => &finding.summary,
        }
    };
    findings.into_iter().map(object).collect()
}

/// A finding left out of the pattern groups as answers and pattern periods hold it.
pub fn excluded_finding_object(finding: &PatternPeriodExcluded) -> Object {
    obj! {
        "reviewId" => &finding.review_id,
        "findingId" => &finding.finding_id,
        "requestId" => &finding.request_id,
        "cause" => finding.cause.as_str(),
        "reason" => &finding.reason,
    }
}

/// The identity of a pattern review: exactly the findings of every cause it groups, whatever their order.
pub fn pattern_review_id(project_id: &str, groups: &[PatternGroup]) -> String {
    let findings = groups.iter().flat_map(|group| &group.findings);
    let key = |finding: &PatternEvidenceFinding| {
        format!("{}:{}:{}", finding.cause.as_str(), finding.review_id, finding.finding_id)
    };
    let mut keys: Vec<String> = findings.map(key).collect();
    sort_utf16(&mut keys);
    hash(obj! { "pattern" => project_id, "findings" => keys })
}

/// The findings of one cause while they are gathered.
#[derive(Default)]
struct Recurrence {
    logical_keys: HashSet<String>,
    findings: Vec<PatternEvidenceFinding>,
}

impl Evolutions {
    /// The execution-method causes that the reviews of a viewer's project found, counted by distinct logical requests, and
    /// every other finding of a request's review with why it does not count: its cause's remedy is not the execution
    /// method, or an improvement holds it already (see [`improvement_progress`]).
    pub async fn pattern_findings(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<PatternFindings> {
        let store = &*self.context.store;
        self.context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        let progress = improvement_progress(ctx, store, project_id).await?;
        let mut recurrences: IndexMap<Cause, Recurrence> = IndexMap::new();
        let mut excluded = Vec::new();
        for review in listed::<Review>(ctx, store, Some(project_id)).await? {
            let review = review.value;
            let Some((assessment, request_id)) = reviewed_request(&review) else { continue };
            let Some(request) = stored::<WorkRequest>(ctx, store, request_id).await? else { continue };
            for finding in &assessment.findings {
                let cause = finding.cause.unwrap_or(Cause::Incidental);
                let holder = progress.holder(&review.id, &finding.id);
                if let Some(reason) = exclusion_reason(cause).or(holder.map(held_reason)) {
                    excluded.push(PatternPeriodExcluded {
                        cause,
                        finding_id: finding.id.clone(),
                        reason: reason.to_owned(),
                        request_id: request.value.id.clone(),
                        review_id: review.id.clone(),
                    });
                    continue;
                }
                let recurrence = recurrences.entry(cause).or_default();
                recurrence.logical_keys.insert(request.value.logical_key.clone());
                recurrence.findings.push(PatternEvidenceFinding {
                    cause,
                    finding_id: finding.id.clone(),
                    request_id: request.value.id.clone(),
                    review_id: review.id.clone(),
                    summary: finding.summary.clone(),
                });
            }
        }
        let group = |(cause, recurrence): (Cause, Recurrence)| PatternGroup {
            cause,
            requests: recurrence.logical_keys.len(),
            findings: recurrence.findings,
        };
        Ok(PatternFindings { groups: recurrences.into_iter().map(group).collect(), excluded })
    }

    /// The groups of [`pattern_findings`](Self::pattern_findings).
    pub async fn patterns(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Vec<PatternGroup>> {
        Ok(self.pattern_findings(ctx, actor_id, project_id).await?.groups)
    }
}

/// The assessment of a finished review of a request, and the request's id; None for any other review.
pub(crate) fn reviewed_request(review: &Review) -> Option<(&ReviewAssessment, &str)> {
    let request_id =
        review.request_id.as_deref().filter(|id| !id.is_empty() && review.kind != ReviewKind::Pattern)?;
    Some((review.assessment.as_ref()?, request_id))
}

fn held_reason(holder: Holder) -> &'static str {
    match holder {
        Holder::Pattern => HELD_BY_PATTERN,
        Holder::Batch => HELD_BY_BATCH,
        Holder::Administrator => HELD_FOR_ADMINISTRATOR,
    }
}
