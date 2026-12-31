use cstore::*;
use reviewtier::*;

#[test]
fn the_approval_counts_are_fixed() {
    assert_eq!([Tier::Low, Tier::Medium, Tier::High].map(required_approvals), [0, 1, 2]);
}

#[test]
fn milo_owns_only_its_tier_labels_and_comment() {
    assert_eq!(tier_label_name(Tier::Medium), "milo:review-medium");
    assert!(is_tier_label("milo:review-high") && !is_tier_label("review-high"));
    assert_eq!(TIER_COMMENT_MARKER, "<!-- milo-review-tier -->");
}

#[test]
fn pull_tasks_are_told_apart_from_workflow_runs() {
    use RunKind::{PullCheck, PullLand, PullRepair, PullReview};
    let tasks: Vec<RunKind> = RunKind::ALL.iter().copied().filter(|kind| is_pull_task(*kind)).collect();
    assert_eq!(tasks, [PullCheck, PullLand, PullRepair, PullReview]);
    assert!(RunKind::ALL.iter().all(|kind| is_workflow_run(*kind) != is_pull_task(*kind)));
}

#[test]
fn tiers_apply_only_on_a_codecommit_project_in_apply_mode() {
    let project = |provider, mode| Project {
        review_mode: mode,
        ..Project::new(SourceConnection::new(provider), ProjectStatus::Active)
    };
    use ProjectReviewMode::{Apply, Display, Manual};
    assert_eq!(review_mode(&project(Provider::Codecommit, None)), Manual);
    assert!(applies_on_codecommit(&project(Provider::Codecommit, Some(Apply))));
    assert!(!applies_on_codecommit(&project(Provider::Github, Some(Apply))));
    assert!(!applies_on_codecommit(&project(Provider::Codecommit, Some(Display))));
    assert!(!applies_on_codecommit(&project(Provider::Codecommit, None)));
}

#[test]
fn a_judgment_is_compared_with_the_confirmed_tier() {
    let unknown = PerspectiveResult::new(Importance::Unknown);
    let judged = |judged: Tier| {
        let perspectives = PullTierJudgmentPerspectives {
            business: unknown.clone(),
            complexity: unknown.clone(),
            novelty: unknown.clone(),
            verification: unknown.clone(),
        };
        PullTierJudgment::new(judged, perspectives, PullTierJudgmentStatus::Judged, judged)
    };
    use TierValidationRowOutcome::{Match, Over, Under, Unknown};
    assert_eq!(validation_outcome(&judged(Tier::Medium), Tier::Medium), Match);
    assert_eq!(validation_outcome(&judged(Tier::High), Tier::Low), Over);
    assert_eq!(validation_outcome(&judged(Tier::Low), Tier::Medium), Under);
    let unknown_only = PullTierJudgment { unknown_only: true, ..judged(Tier::High) };
    assert_eq!(validation_outcome(&unknown_only, Tier::High), Unknown);
    let stopped = PullTierJudgment { status: PullTierJudgmentStatus::Stopped, ..judged(Tier::High) };
    assert_eq!(validation_outcome(&stopped, Tier::High), Unknown);
}
