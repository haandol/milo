use std::collections::HashMap;

use cstore::{
    Cause, EvolutionTargetKind, ImprovementPoint, ImprovementPointEnforcement, ImprovementPointProposal, Review,
    ReviewAssessment, ReviewEvidencePattern, ReviewProposal,
};

use crate::proposed_enforcement;

/// The execution-method proposals of a finished pattern review, one point each, in the review's order: a proposal to the
/// profile whose first finding names a cause, with that cause, the different requests whose grouped findings have it (in
/// UTF-16 order), the proposal's change, reason and the check it proposes for the rule or why it proposes none, and the
/// enforcement it plans. A proposal that waits for the administrator (see [`awaiting_administrator`]) is no point.
pub fn improvement_points(review: &Review) -> Vec<ImprovementPoint> {
    let Some((pattern, assessment)) = finished_pattern(review) else { return Vec::new() };
    profile_proposals(assessment)
        .into_iter()
        .filter(|(proposal, cause)| !awaits_administrator(pattern, proposal, *cause))
        .map(|(proposal, cause)| ImprovementPoint {
            id: proposal.id.clone(),
            cause,
            request_ids: requests_of(pattern, cause),
            enforcement: Some(proposed_enforcement(proposal.registered_check.as_deref())),
            check_required: is_check_required(pattern, cause).then_some(true),
            proposal: ImprovementPointProposal {
                before: proposal.before.clone(),
                after: proposal.after.clone(),
                reason: proposal.reason.clone(),
                registered_check: proposal.registered_check.clone(),
                no_check_reason: proposal.no_check_reason.clone(),
            },
        })
        .collect()
}

/// The causes of the proposals of a finished pattern review that wait for the administrator, in the review's order: those
/// for a cause the review's evidence names as needing a check that propose no registered check. Such a proposal stays out
/// of its batch, its `noCheckReason` saying why the rule cannot be checked mechanically.
pub fn awaiting_administrator(review: &Review) -> Vec<Cause> {
    let Some((pattern, assessment)) = finished_pattern(review) else { return Vec::new() };
    profile_proposals(assessment)
        .into_iter()
        .filter(|(proposal, cause)| awaits_administrator(pattern, proposal, *cause))
        .map(|(_, cause)| cause)
        .collect()
}

fn finished_pattern(review: &Review) -> Option<(&ReviewEvidencePattern, &ReviewAssessment)> {
    review.evidence.pattern.as_ref().zip(review.assessment.as_ref())
}

/// The proposals to the profile, each with the cause its first finding names. One whose first finding names none is left
/// out: accepting a review leaves only proposals whose findings name one of the grouped causes.
fn profile_proposals(assessment: &ReviewAssessment) -> Vec<(&ReviewProposal, Cause)> {
    let causes: HashMap<&str, Option<Cause>> =
        assessment.findings.iter().map(|finding| (finding.id.as_str(), finding.cause)).collect();
    assessment
        .proposals
        .iter()
        .filter(|proposal| proposal.target == EvolutionTargetKind::Profile)
        .filter_map(|proposal| Some((proposal, (*causes.get(proposal.finding_ids.first()?.as_str())?)?)))
        .collect()
}

fn awaits_administrator(pattern: &ReviewEvidencePattern, proposal: &ReviewProposal, cause: Cause) -> bool {
    is_check_required(pattern, cause)
        && proposed_enforcement(proposal.registered_check.as_deref()) == ImprovementPointEnforcement::Guidance
}

/// Whether the evidence names the cause as one a guidance sentence no longer answers.
fn is_check_required(pattern: &ReviewEvidencePattern, cause: Cause) -> bool {
    pattern.check_required_causes.as_ref().is_some_and(|causes| causes.contains(&cause))
}

fn requests_of(pattern: &ReviewEvidencePattern, cause: Cause) -> Vec<String> {
    let mut requests: Vec<String> = pattern
        .findings
        .iter()
        .filter(|finding| finding.cause == cause)
        .map(|finding| finding.request_id.clone())
        .collect();
    js::sort_utf16(&mut requests);
    requests.dedup();
    requests
}
