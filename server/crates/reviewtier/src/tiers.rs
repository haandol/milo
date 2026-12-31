use cstore::{
    FixedCategory, Project, ProjectReviewMode, Provider, PullTierJudgment, PullTierJudgmentStatus,
    ReviewPerspective, RunKind, TierValidationRowOutcome,
};

/// The amount of human review a Milo pull request needs before it is merged: low merges without a human approval,
/// medium needs one reviewer and high two. A tier is never itself an approval.
pub use cstore::PullTierLabel as Tier;

/// The four perspectives a pull request is judged from, in their fixed order: business importance, complexity,
/// difference from existing code and verification evidence.
pub const PERSPECTIVES: [ReviewPerspective; 4] = [
    ReviewPerspective::Business,
    ReviewPerspective::Complexity,
    ReviewPerspective::Novelty,
    ReviewPerspective::Verification,
];

/// The categories that make a pull request high whatever any rubric or perspective says: permissions, authentication
/// and secrets; execution instructions and harness; CI and check configuration; automation policies and tier rubrics;
/// decision contracts; infrastructure and deployment; storage migrations.
pub const FIXED_CATEGORIES: [FixedCategory; 7] = [
    FixedCategory::Permissions,
    FixedCategory::Instructions,
    FixedCategory::Ci,
    FixedCategory::Policy,
    FixedCategory::Contracts,
    FixedCategory::Infrastructure,
    FixedCategory::Storage,
];

/// The human approvals a tier requires: 0, 1 and 2. A rubric or a review can never change these numbers.
pub const fn required_approvals(tier: Tier) -> u32 {
    domain::tier_rank(tier)
}

/// The higher of two tiers.
pub const fn higher_tier(a: Tier, b: Tier) -> Tier {
    if domain::tier_above(b, a) { b } else { a }
}

/// Compares a judgment with the tier a person confirmed for the same case. A case judged high only because a
/// perspective was unknown, or whose review stopped, counts as unknown rather than as an over-tier.
pub fn validation_outcome(judgment: &PullTierJudgment, expected: Tier) -> TierValidationRowOutcome {
    if judgment.status == PullTierJudgmentStatus::Stopped || judgment.unknown_only {
        TierValidationRowOutcome::Unknown
    } else if judgment.judged == expected {
        TierValidationRowOutcome::Match
    } else if domain::tier_above(judgment.judged, expected) {
        TierValidationRowOutcome::Over
    } else {
        TierValidationRowOutcome::Under
    }
}

/// Starts the label names Milo owns on a pull request; every other label is left as it is.
const TIER_LABEL_PREFIX: &str = "milo:review-";

/// The label that shows a tier on a pull request.
pub fn tier_label_name(tier: Tier) -> String {
    format!("{TIER_LABEL_PREFIX}{tier}")
}

/// Whether a label is one Milo owns.
pub fn is_tier_label(label: &str) -> bool {
    label.starts_with(TIER_LABEL_PREFIX)
}

/// Marks the one Milo tier comment so it is found and updated in place, and never read as human feedback.
pub const TIER_COMMENT_MARKER: &str = "<!-- milo-review-tier -->";

/// Whether a run of the kind is a pull request task. They run outside the profile workflow: reviews and re-checks use
/// no round; a conflict resolution or a CI repair counts as one modifying round of its request, and an improvement batch
/// counts the rounds of its own points.
pub const fn is_pull_task(kind: RunKind) -> bool {
    matches!(kind, RunKind::PullReview | RunKind::PullCheck | RunKind::PullLand | RunKind::PullRepair)
}

/// Whether a run of the kind is workflow work, every kind but the pull request tasks; only it travels as a work input to
/// the profile's steps.
pub const fn is_workflow_run(kind: RunKind) -> bool {
    !is_pull_task(kind)
}

/// The project's review-tier processing; a project without one is manual.
pub fn review_mode(project: &Project) -> ProjectReviewMode {
    project.review_mode.unwrap_or(ProjectReviewMode::Manual)
}

/// Whether tier processing applies its tiers on the provider: a CodeCommit project in apply mode.
pub fn applies_on_codecommit(project: &Project) -> bool {
    project.connection.provider == Provider::Codecommit && review_mode(project) == ProjectReviewMode::Apply
}
