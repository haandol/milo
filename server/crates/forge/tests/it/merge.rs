use base::Result;
use connectors::source::{Authority, Port};
use cstore::{CiCheckStatus, Provider, RemotePull};
use ctx::Ctx;
use domain::{Code, external_checks_passed};
use jsjson::{Object, Value, obj};

use crate::fake::{Counted, credential, ctx, refusal};
use crate::probe::MERGE_REASON;
use crate::wire::{KINDS, Wire, base, head};

impl Wire {
    async fn merge(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<()> {
        self.connector.merge(&ctx(), &self.connection, &credential(), pull, &["test".into()], authority).await
    }

    /// Whether the required check has passed.
    fn has_passed(pull: &RemotePull) -> bool {
        external_checks_passed(&["test".into()], pull)
    }
}

#[tokio::test]
async fn github_squash_merges_the_checked_head() {
    let wire = Wire::new(Provider::Github);
    let pull = wire.pull().await;
    let authority = Counted::default();
    wire.merge(&pull, &authority).await.unwrap();
    assert_eq!(wire.written_lines(), ["PUT /repos/team/repository/pulls/1/merge"]);
    assert_eq!(wire.writes()[0].body, obj! { "sha" => head(), "merge_method" => "squash" }.into());
    assert_eq!(authority.count(), 2);
}

#[tokio::test]
async fn gitlab_puts_the_checked_head_on_the_merge_train() {
    let wire = Wire::new(Provider::Gitlab);
    let pull = wire.pull().await;
    let authority = Counted::default();
    wire.merge(&pull, &authority).await.unwrap();
    assert_eq!(wire.written_lines(), ["POST /api/v4/projects/team%2Frepository/merge_trains/merge_requests/1"]);
    assert_eq!(wire.writes()[0].body, obj! { "sha" => head(), "auto_merge" => true }.into());
    assert_eq!(authority.count(), 2);
    assert!(wire.pull().await.merge_queued);
}

/// The merge train is used only where its guarantees are verified: merged results are tested, and only a successful pipeline
/// merges. Elsewhere Milo still publishes the merge request, says what it misses and leaves the merge to people, also for
/// one it decided to merge before the project changed.
#[tokio::test]
async fn gitlab_without_a_verified_merge_train_gets_no_merge_from_milo() {
    let developer = obj! { "project_access" => obj! { "access_level" => 30 } };
    for (setting, value) in [
        ("merge_trains_enabled", false.into()),
        ("merge_trains_enabled", Value::Null),
        ("merge_pipelines_enabled", false.into()),
        ("only_allow_merge_if_pipeline_succeeds", false.into()),
        ("allow_merge_on_skipped_pipeline", true.into()),
        ("permissions", Value::from(developer)),
    ] {
        let wire = Wire::new(Provider::Gitlab);
        let decided = wire.pull().await;
        wire.state().project = Object::new().with(setting, value);

        let probe = wire.connector.probe(&ctx(), wire.target(), &credential()).await.unwrap();
        let capabilities = probe.capabilities;
        assert_eq!((capabilities.merge, capabilities.merge_strategy), (Some(false), None), "{setting}");
        assert_eq!(capabilities.publish, Some(true), "{setting}");
        assert!(capabilities.reasons.iter().any(|reason| reason == MERGE_REASON), "{setting}");

        let authority = Counted::default();
        assert_eq!(refusal(wire.merge(&decided, &authority).await), Code::Conflict, "{setting}");
        assert_eq!((wire.written_lines(), authority.count()), (vec![], 0), "{setting}");
        assert!(!wire.pull().await.merge_queued, "{setting}");
    }
}

#[tokio::test]
async fn a_replaced_repository_is_not_merged_into() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        let pull = wire.pull().await;
        wire.state().repository_id = 2;
        let authority = Counted::default();
        assert_eq!(refusal(wire.merge(&pull, &authority).await), Code::Conflict, "{provider}");
        assert_eq!((wire.written_lines(), authority.count()), (vec![], 0));
    }
}

#[tokio::test]
async fn a_pull_request_retargeted_before_or_after_its_review_is_not_merged() {
    for is_before in [true, false] {
        let wire = Wire::new(Provider::Github);
        if is_before {
            wire.state().target_branch = "release";
        }
        let pull = wire.pull().await;
        wire.state().target_branch = "release";
        assert_eq!(refusal(wire.merge(&pull, &Counted::default()).await), Code::Conflict);
        assert!(wire.writes().is_empty());
    }
}

/// A failing check run that the protection does not require makes GitHub report the pull request unstable instead of
/// clean; the protection still admits the merge, so the required check that passed attests the current target. A blocked
/// one attests nothing.
#[tokio::test]
async fn a_required_check_of_an_unstable_pull_request_attests_the_target() {
    let wire = Wire::new(Provider::Github);
    let bot = obj! {
        "id" => 32, "name" => "style-bot", "head_sha" => head(), "status" => "completed", "conclusion" => "failure",
        "app" => obj! { "id" => 9, "slug" => "style-bot" },
    };
    wire.state().more_checks = vec![bot];
    wire.state().pull = obj! { "mergeable_state" => "unstable" };
    let pull = wire.pull().await;
    assert_eq!((&*pull.checks[0].name, &pull.checks[0].base_sha), ("test", &Some(base())));
    assert!(pull.protection_satisfied == Some(true) && Wire::has_passed(&pull));
    assert_eq!((pull.checks[1].status, pull.checks[1].enforced), (CiCheckStatus::Failed, false));
    wire.merge(&pull, &Counted::default()).await.unwrap();
    assert_eq!(wire.written_lines(), ["PUT /repos/team/repository/pulls/1/merge"]);

    wire.forget();
    wire.state().pull = obj! { "mergeable_state" => "blocked" };
    let blocked = wire.pull().await;
    assert_eq!((&blocked.checks[0].base_sha, blocked.protection_satisfied), (&None, Some(false)));
    assert!(!Wire::has_passed(&blocked));
    assert_eq!(refusal(wire.merge(&blocked, &Counted::default()).await), Code::Conflict);
    assert!(wire.writes().is_empty());
}

#[tokio::test]
async fn a_protection_lowered_since_the_decision_stops_the_merge() {
    let wire = Wire::new(Provider::Github);
    wire.state().required_reviews = 1;
    let decided = wire.pull().await;
    wire.state().required_reviews = 0;
    assert_eq!(refusal(wire.merge(&decided, &Counted::default()).await), Code::Conflict);
    assert!(wire.writes().is_empty());
}

#[tokio::test]
async fn what_changed_since_the_pull_request_was_read_stops_the_merge() {
    let changed = "f".repeat(40);
    for changes in [
        obj! { "head" => obj! { "sha" => &changed, "ref" => "milo/test" } },
        obj! { "draft" => true },
        obj! { "mergeable" => false },
        obj! { "auto_merge" => obj! {} },
        obj! { "state" => "closed" },
        obj! { "state" => "closed", "merged_at" => "2026-11-20T00:00:00Z" },
    ] {
        let wire = Wire::new(Provider::Github);
        let pull = wire.pull().await;
        wire.state().pull = changes.clone();
        let authority = Counted::default();
        assert_eq!(refusal(wire.merge(&pull, &authority).await), Code::Conflict, "{changes:?}");
        assert_eq!((wire.written_lines(), authority.count()), (vec![], 0));
    }
}

/// Branch protection takes a required check that was skipped or ended neutral as satisfied, and so does Milo; any other
/// conclusion of a completed one fails it.
#[tokio::test]
async fn only_a_passing_conclusion_of_the_required_check_is_merged() {
    for (conclusion, passes) in [
        ("success", true),
        ("skipped", true),
        ("neutral", true),
        ("failure", false),
        ("cancelled", false),
        ("timed_out", false),
        ("action_required", false),
        ("stale", false),
        ("startup_failure", false),
    ] {
        let wire = Wire::new(Provider::Github);
        wire.state().conclusion = conclusion;
        let pull = wire.pull().await;
        let status = if passes { CiCheckStatus::Passed } else { CiCheckStatus::Failed };
        assert_eq!((pull.checks.len(), pull.checks[0].status), (1, status), "{conclusion}");
        assert_eq!(Wire::has_passed(&pull), passes, "{conclusion}");
        let merged = wire.merge(&pull, &Counted::default()).await;
        if passes {
            merged.unwrap();
            assert_eq!(wire.written_lines(), ["PUT /repos/team/repository/pulls/1/merge"], "{conclusion}");
        } else {
            assert_eq!(refusal(merged), Code::NotReady, "{conclusion}");
            assert!(wire.writes().is_empty(), "{conclusion}");
        }
    }
}

#[test]
fn a_check_run_that_has_not_completed_is_pending() {
    for status in ["queued", "in_progress", "waiting"] {
        assert_eq!(forge::check_run_status(&status.into(), &Value::Null), CiCheckStatus::Pending, "{status}");
    }
    assert_eq!(forge::check_run_status(&"completed".into(), &Value::Null), CiCheckStatus::Failed);
}

#[tokio::test]
async fn a_required_check_that_failed_since_stops_the_merge() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        let pull = wire.pull().await;
        wire.state().conclusion = "failure";
        assert_eq!(refusal(wire.merge(&pull, &Counted::default()).await), Code::NotReady, "{provider}");
        assert!(wire.writes().is_empty());
    }
}

#[tokio::test]
async fn a_required_check_the_provider_does_not_enforce_stops_the_merge() {
    for provider in KINDS {
        let wire = Wire::new(provider);
        let pull = wire.pull().await;
        wire.state().enforced = false;
        assert_eq!(refusal(wire.merge(&pull, &Counted::default()).await), Code::NotReady, "{provider}");
        assert!(wire.writes().is_empty());
    }
}

#[tokio::test]
async fn an_authority_that_ended_during_the_reads_keeps_the_merge_unsent() {
    let wire = Wire::new(Provider::Github);
    let pull = wire.pull().await;
    let refused = |_: Ctx| async { domain::fail(Code::Forbidden) };
    assert_eq!(refusal(wire.merge(&pull, &refused).await), Code::Forbidden);
    assert!(wire.writes().is_empty());
}

#[tokio::test]
async fn only_a_queued_gitlab_merge_request_is_taken_off_its_automatic_merge() {
    for (provider, merge_queued, written) in [
        (Provider::Github, true, None),
        (Provider::Gitlab, false, None),
        (Provider::Gitlab, true, Some("/merge_requests/1/cancel_merge_when_pipeline_succeeds")),
    ] {
        let wire = Wire::new(provider);
        let pull = RemotePull { merge_queued, ..crate::fake::pull_at(&head()) };
        let authority = Counted::default();
        let connector = &wire.connector;
        connector.cancel_merge(&ctx(), &wire.connection, &credential(), &pull, &authority).await.unwrap();
        let written = written.map(|path| format!("POST /api/v4/projects/team%2Frepository{path}"));
        assert_eq!(authority.count(), if written.is_some() { 2 } else { 0 });
        assert_eq!(wire.lines(), Vec::from_iter(written));
    }
}

#[tokio::test]
async fn a_closed_gitlab_merge_request_stays_unmerged_and_its_branch_is_deleted() {
    let wire = Wire::new(Provider::Gitlab);
    let pull = wire.pull().await;
    let authority = Counted::default();
    let connector = &wire.connector;
    assert!(connector.close_pull(&ctx(), &wire.connection, &credential(), &pull, &authority).await.unwrap());
    let paths = [
        "PUT /api/v4/projects/team%2Frepository/merge_requests/1",
        "DELETE /api/v4/projects/team%2Frepository/repository/branches/milo%2Ftest",
    ];
    assert_eq!(wire.written_lines(), paths);
    assert_eq!(wire.writes()[0].body, obj! { "state_event" => "close" }.into());
    assert_eq!(authority.count(), 2);
}
