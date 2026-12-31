use connectors::source::Port;
use cstore::{CiCheckStatus, FileKind, Provider, PullCommentKind, RemotePullState};
use domain::Code;
use jsjson::{Value, arr, obj};
use schemaset::Nullable;

use crate::fake::{credential, ctx, refusal, sha, user};
use crate::wire::{Wire, base, head};

#[tokio::test]
async fn a_number_that_is_none_is_refused_unsent() {
    let wire = Wire::new(Provider::Github);
    for id in ["", "1/files", "../1", "١"] {
        let pull = wire.connector.pull(&ctx(), wire.target(), &credential(), id).await;
        assert_eq!(refusal(pull), Code::InvalidInput, "{id}");
    }
    assert!(wire.sent().is_empty());
}

#[tokio::test]
async fn what_people_wrote_is_kept_and_an_unreadable_list_of_comments_is_unknown() {
    let wire = Wire::new(Provider::Github);
    let pull = wire.pull().await;
    let comments = pull.comments.unwrap();
    let [review, comment] = &*comments else { panic!("{comments:?}") };
    assert_eq!((&*review.id, &*review.author, review.kind), ("review-11", "domain-lead", PullCommentKind::Review));
    assert_eq!(review.state.as_deref(), Some("COMMENTED"));
    assert_eq!(review.body, "Refunds after 14 days must be rejected.");
    assert_eq!(review.at, js::date_parse("2026-11-13T01:00:00Z"));
    assert_eq!((&*comment.id, comment.kind, &comment.state), ("comment-22", PullCommentKind::Comment, &None));
    assert_eq!(comment.body, "Please also notify the customer.");

    wire.state().deny_comments = true;
    let unknown = wire.pull().await;
    assert_eq!((unknown.comments, unknown.head_sha), (None, pull.head_sha));
}

#[tokio::test]
async fn the_newest_fifty_comments_are_kept_each_cut_to_its_first_four_thousand_units() {
    let wire = Wire::new(Provider::Github);
    let comment = |id: i64, at: String, body: &str| {
        obj! { "id" => id, "body" => body, "created_at" => at, "user" => user(1, "a") }
    };
    let mut comments: Vec<_> =
        (0..60).map(|minute| comment(minute, format!("2026-11-13T02:{minute:02}:00Z"), "text")).collect();
    // No readable time is the oldest; at the same time the ids decide.
    comments.push(comment(100, "yesterday".into(), "text"));
    comments.push(comment(200, "2026-11-13T03:00:00Z".into(), &format!("{}😀", "t".repeat(3999))));
    comments.push(comment(3, "2026-11-13T03:00:00Z".into(), "<!-- milo-review-tier --> low"));
    comments.push(comment(150, "2026-11-13T03:00:00Z".into(), "text"));
    comments.reverse();
    wire.state().comments = comments.into();
    let kept = wire.pull().await.comments.unwrap();
    let ids: Vec<&str> = kept.iter().map(|comment| &*comment.id).collect();
    let mut expected: Vec<String> = (12..60).map(|id| format!("comment-{id}")).collect();
    expected.extend(["comment-150".into(), "comment-200".into()]);
    assert_eq!(ids, expected);
    assert_eq!(kept[49].body, format!("{}\u{fffd}", "t".repeat(3999)));
}

#[tokio::test]
async fn gitlab_hunk_lines_that_begin_like_file_headers_are_counted() {
    let wire = Wire::new(Provider::Gitlab);
    wire.state().patch = "--- a/docs/guide.md\n+++ b/docs/guide.md\n@@ -1,4 +1,4 @@\n---a\n---b\n---c\n---d\n+++a\n+++b\n+++c\n+++d\n";
    let file = &wire.pull().await.files[0];
    assert_eq!((file.additions, file.deletions, file.kind), (4.0, 4.0, FileKind::Text));

    wire.state().patch = "unavailable hunk";
    assert_eq!(wire.pull().await.files[0].kind, FileKind::Unknown);
}

#[tokio::test]
async fn a_merge_commit_is_read_only_from_a_merged_pull_request() {
    let wire = Wire::new(Provider::Github);
    let open = wire.pull().await;
    assert_eq!((open.state, open.merge_commit_sha), (RemotePullState::Open, None));
    let landed = sha("landed");
    wire.state().pull =
        obj! { "state" => "closed", "merged_at" => "2026-11-20T00:00:00Z", "merge_commit_sha" => &landed };
    let merged = wire.pull().await;
    assert_eq!((merged.state, merged.merge_commit_sha), (RemotePullState::Merged, Some(landed)));
    wire.state().pull = obj! { "state" => "closed" };
    assert_eq!(wire.pull().await.state, RemotePullState::Closed);
}

#[tokio::test]
async fn a_head_has_the_target_tip_or_not_and_is_unknown_when_they_cannot_be_compared() {
    let wire = Wire::new(Provider::Github);
    assert_eq!(wire.pull().await.up_to_date, Nullable::Null);
    for (status, up_to_date) in [("diverged", false), ("ahead", true)] {
        wire.state().comparisons = [(format!("{}...{}", base(), head()), status)].into();
        assert_eq!(wire.pull().await.up_to_date, Nullable::Value(up_to_date), "{status}");
    }
    // Nothing is integrated into a pull request that ended.
    wire.state().pull = obj! { "state" => "closed" };
    wire.forget();
    assert_eq!(wire.pull().await.up_to_date, Nullable::Null);
    assert!(!wire.lines().iter().any(|line| line.contains("/compare/")));
}

#[tokio::test]
async fn a_check_names_the_run_it_comes_from() {
    let wire = Wire::new(Provider::Github);
    wire.state().conclusion = "failure";
    let checks = wire.pull().await.checks;
    assert_eq!((checks.len(), &*checks[0].name, checks[0].status), (1, "test", CiCheckStatus::Failed));
    assert_eq!(checks[0].execution, Nullable::Value("31".into()));
}

#[tokio::test]
async fn a_check_is_trusted_by_its_app_and_enforced_by_name_or_app() {
    let wire = Wire::new(Provider::Github);
    let run = |name: &str, app: Value| {
        obj! { "id" => 40, "name" => name, "head_sha" => head(), "status" => "completed", "conclusion" => "success", "app" => app }
    };
    let app = |id: i64| Value::from(obj! { "id" => id, "slug" => "other-ci" });
    {
        let mut state = wire.state();
        state.more_checks =
            [("bound", 9), ("bound", 8), ("any", 9), ("null", 9), ("unstated", 9), ("context", 9), ("free", 9)]
                .map(|(name, id)| run(name, app(id)))
                .into();
        state.more_checks.push(run("unstated", Value::Null));
        state.protection = obj! { "required_status_checks" => obj! {
            "strict" => true,
            "contexts" => ["context"],
            "checks" => arr![
                obj! { "context" => "bound", "app_id" => 9 },
                obj! { "context" => "any", "app_id" => -1 },
                obj! { "context" => "null", "app_id" => Value::Null },
                obj! { "context" => "unstated" },
            ],
        } };
    }
    let checks = wire.pull().await.checks;
    let judged: Vec<_> = checks[1..].iter().map(|check| (&*check.name, check.trusted, check.enforced)).collect();
    assert_eq!(
        judged,
        [
            ("bound", true, true),
            // The name alone is not enough: any app can use it.
            ("bound", false, false),
            ("any", false, true),
            ("null", false, true),
            ("unstated", false, false),
            ("context", false, true),
            ("free", false, false),
            ("unstated", false, true),
        ]
    );
}

#[tokio::test]
async fn approvals_count_on_the_head_and_are_those_the_protection_requires() {
    let wire = Wire::new(Provider::Github);
    let review = |id: i64, state: &str, commit: String| {
        obj! { "id" => 1, "state" => state, "commit_id" => commit, "body" => "", "user" => user(id, "a") }
    };
    for (reviews, satisfied) in [
        (arr![review(1, "APPROVED", head())], false),
        (arr![review(1, "APPROVED", head()), review(2, "APPROVED", head())], true),
        (arr![review(1, "APPROVED", head()), review(1, "APPROVED", head())], false),
        (arr![review(1, "APPROVED", head()), review(2, "APPROVED", base())], false),
        (
            arr![
                review(1, "APPROVED", head()),
                review(2, "APPROVED", head()),
                review(3, "CHANGES_REQUESTED", base())
            ],
            false,
        ),
    ] {
        {
            let mut state = wire.state();
            state.required_reviews = 2;
            state.reviews = reviews.clone();
        }
        let pull = wire.pull().await;
        assert_eq!(pull.required_approvals, Nullable::Value(2.0));
        assert_eq!(pull.approvals_satisfied, Some(satisfied), "{reviews:?}");
    }
    // A count that is none satisfies nothing and is not stated.
    let reviews = obj! { "required_approving_review_count" => "two" };
    wire.state().protection = obj! { "required_pull_request_reviews" => reviews };
    let pull = wire.pull().await;
    assert_eq!((pull.required_approvals, pull.approvals_satisfied), (Nullable::Null, Some(false)));
}

#[tokio::test]
async fn a_merge_conflict_is_unknown_only_while_github_answers_null() {
    let wire = Wire::new(Provider::Github);
    for (mergeable, conflict) in [
        (true.into(), Some(false)),
        (false.into(), Some(true)),
        (Value::Null, None),
        (Value::Undefined, Some(true)),
    ] {
        wire.state().pull = obj! { "mergeable" => mergeable };
        assert_eq!(wire.pull().await.conflict, conflict);
    }
}

#[tokio::test]
async fn a_list_github_cut_short_makes_the_pull_request_incomplete() {
    let wire = Wire::new(Provider::Github);
    assert!(wire.pull().await.complete);
    for changed_files in [Value::from(2), Value::Undefined] {
        wire.state().pull = obj! { "changed_files" => changed_files };
        assert!(!wire.pull().await.complete);
    }
}
