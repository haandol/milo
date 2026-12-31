use base::Result;
use connectors::source::{Port, ReviewRequest, Reviewer, TierComment};
use cstore::{Nullable, RemotePull};
use domain::{ApprovalRule, Code, PullCommit, PullReview, PullReviewState, ReviewStatus};
use jsjson::{arr, obj};
use reviewtier::{TIER_COMMENT_MARKER, Tier};

use crate::aws::{ALICE, Comment};
use crate::harness::{Counted, Harness, TASK, credential, ctx, refusal};

/// The name of Milo's own approval rule.
const RULE: &str = "milo-review-tier";

const USER: &str = "arn:aws:iam::123456789012:user/alice";

/// The content of a rule that requires this many approvals from anyone.
fn team_rule(required: u32) -> String {
    format!(
        r#"{{"Version":"2018-11-08","Statements":[{{"Type":"Approvers","NumberOfApprovalsNeeded":{required}}}]}}"#
    )
}

fn reviewer(name: &str) -> Reviewer {
    Reviewer { identity: format!("arn:aws:iam::123456789012:user/{name}"), display_name: name.into() }
}

/// A request that names its reviewers in a comment.
fn request(required: u32, names: &[&str]) -> ReviewRequest {
    ReviewRequest { required, reviewers: names.iter().copied().map(reviewer).collect(), announce: true }
}

/// Milo's rule for the request of these approvals from alice.
fn alices_rule(required: f64) -> ApprovalRule {
    ApprovalRule { required, members: vec![USER.into()], overridden: false }
}

impl Harness {
    async fn review_of(&self, pull: &RemotePull, milo_heads: &[String]) -> PullReviewState {
        self.source.review_state(&ctx(), &self.connection, &credential(), pull, milo_heads).await.unwrap()
    }

    /// The review of a head Milo published.
    async fn review(&self, pull: &RemotePull) -> PullReviewState {
        self.review_of(pull, std::slice::from_ref(&pull.head_sha)).await
    }

    async fn ask(&self, pull: &RemotePull, request: &ReviewRequest, authority: &Counted) -> Result<()> {
        self.source.request_review(&ctx(), &self.connection, &credential(), pull, request, authority).await
    }

    async fn asked(&self, pull: &RemotePull, request: &ReviewRequest) {
        self.ask(pull, request, &Counted::default()).await.unwrap();
    }

    /// The texts of the pull request's comments.
    fn comments(&self) -> Vec<String> {
        self.aws().pulls["1"].comments.iter().map(|comment| comment.content.clone()).collect()
    }

    async fn upsert(&self, pull: &RemotePull, id: Option<&str>, body: &str) -> Result<String> {
        let authority = Counted::default();
        self.source.upsert_tier_comment(&ctx(), &self.connection, &credential(), pull, id, body, &authority).await
    }

    async fn tier_comment(&self, pull: &RemotePull) -> Result<Option<TierComment>> {
        self.source.tier_comment(&ctx(), &self.connection, &credential(), pull).await
    }

    fn rule_writes(&self) -> usize {
        self.sent("CreatePullRequestApprovalRule").len() + self.sent("UpdatePullRequestApprovalRuleContent").len()
    }
}

#[tokio::test]
async fn milo_keeps_one_rule_and_removes_only_that_one_when_no_approval_is_needed() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.aws().pulls["1"].rules.insert("team-rule".into(), team_rule(1));
    harness.asked(&pull, &request(2, &["alice", "bob"])).await;
    // CodeCommit stores the content as it is sent.
    let content = r#"{"Version":"2018-11-08","Statements":[{"Type":"Approvers","NumberOfApprovalsNeeded":2,"ApprovalPoolMembers":["arn:aws:iam::123456789012:user/alice","arn:aws:iam::123456789012:user/bob"]}]}"#;
    assert_eq!(harness.aws().pulls["1"].rules[RULE], content);
    let members = vec![reviewer("alice").identity, reviewer("bob").identity];
    let state = harness.review(&pull).await;
    assert_eq!(state.rule, Some(ApprovalRule { required: 2.0, members: members.clone(), overridden: false }));
    assert_eq!((state.requested, state.commits, state.complete), (members, vec![], true));

    let (connection, authority) = (&harness.connection, Counted::default());
    harness.source.withdraw_review(&ctx(), connection, &credential(), &pull, &[], &authority).await.unwrap();
    assert_eq!(authority.count(), 1);
    assert_eq!(harness.review(&pull).await.rule, None);
    let rules = harness.aws().pulls["1"].rules.clone();
    assert_eq!(rules.into_iter().collect::<Vec<_>>(), [("team-rule".to_owned(), team_rule(1))]);
    // Without a rule of Milo's there is nothing to remove.
    harness.forget();
    let authority = Counted::default();
    harness.ask(&pull, &request(0, &[]), &authority).await.unwrap();
    assert_eq!((authority.count(), harness.sent("DeletePullRequestApprovalRule").len()), (0, 0));
}

#[tokio::test]
async fn a_revoked_approval_is_dismissed() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let bob = "arn:aws:iam::123456789012:user/engineering/Bob";
    harness.aws().hook = Some(Box::new(move |_, name, _| {
        let approvals = arr![
            obj! { "userArn" => ALICE, "approvalState" => "APPROVE" },
            obj! { "userArn" => bob, "approvalState" => "REVOKE" },
            obj! { "approvalState" => "APPROVE" },
        ];
        (name == "GetPullRequestApprovalStates").then(|| Ok(obj! { "approvals" => approvals }.into()))
    }));
    let review = |identity: &str, state| PullReview {
        identity: identity.into(),
        state,
        sha: Some(pull.head_sha.clone()),
        bot: false,
    };
    let reviews = [review(ALICE, ReviewStatus::Approved), review(bob, ReviewStatus::Dismissed)];
    assert_eq!(harness.review(&pull).await.reviews, reviews);
}

#[tokio::test]
async fn more_approvals_than_reviewers_can_be_asked_for_and_a_rule_without_reviewers_is_refused() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.asked(&pull, &request(2, &["alice"])).await;
    assert_eq!(harness.review(&pull).await.rule, Some(alices_rule(2.0)));
    assert_eq!(harness.comments(), ["Milo 리뷰 요청: 필요 승인 2건 · 요청 대상 alice"]);
    let calls = harness.call_count();
    let authority = Counted::default();
    assert_eq!(refusal(harness.ask(&pull, &request(2, &[]), &authority).await), Code::InvalidInput);
    assert_eq!((authority.count(), harness.call_count()), (0, calls));
}

#[tokio::test]
async fn the_comment_mentions_nobody() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let mut asked = request(1, &["alice"]);
    asked.reviewers[0].display_name = "@all <b>`x`\r\n".into();
    harness.asked(&pull, &asked).await;
    assert_eq!(harness.comments(), ["Milo 리뷰 요청: 필요 승인 1건 · 요청 대상  all  b  x   "]);
}

#[tokio::test]
async fn a_silent_request_only_sets_the_rule_and_a_rule_in_place_is_not_written_again() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let silent = ReviewRequest { announce: false, ..request(2, &["alice"]) };
    harness.asked(&pull, &silent).await;
    assert_eq!(harness.review(&pull).await.rule, Some(alices_rule(2.0)));
    assert!(harness.comments().is_empty());

    harness.forget();
    harness.asked(&pull, &request(2, &["alice"])).await;
    assert_eq!(harness.rule_writes(), 0);
    assert_eq!(harness.comments(), ["Milo 리뷰 요청: 필요 승인 2건 · 요청 대상 alice"]);
    let authority = Counted::default();
    harness.ask(&pull, &silent, &authority).await.unwrap();
    assert_eq!((authority.count(), harness.rule_writes()), (0, 0));

    // Another count or another reviewer is another rule.
    for (required, name) in [(1, "alice"), (1, "bob")] {
        harness.asked(&pull, &ReviewRequest { announce: false, ..request(required, &[name]) }).await;
    }
    assert_eq!(harness.sent("UpdatePullRequestApprovalRuleContent").len(), 2);
}

#[tokio::test]
async fn a_review_is_asked_for_only_at_the_head_that_was_read() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let pushed = harness.aws().commit_on(&pull.head_sha, "human.txt", "human\n");
    harness.aws().branches[TASK] = pushed;
    harness.forget();
    let authority = Counted::default();
    assert_eq!(refusal(harness.ask(&pull, &request(1, &["alice"]), &authority).await), Code::Conflict);
    assert_eq!(refusal(harness.upsert(&pull, None, TIER_COMMENT_MARKER).await), Code::Conflict);
    assert_eq!((authority.count(), harness.rule_writes(), harness.comments().len()), (0, 0, 0));
}

#[tokio::test]
async fn the_approvals_the_other_rules_require_are_read_and_unknown_when_one_cannot_be() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let required = async || harness.pull(&pull.remote_id).await.required_approvals;
    assert_eq!(required().await, Nullable::Value(0.0));
    harness.aws().pulls["1"].rules.insert("team-rule".into(), team_rule(2));
    harness.asked(&pull, &request(3, &["alice"])).await;
    assert_eq!(required().await, Nullable::Value(2.0));
    let odd = r#"{"Version":"2018-11-08","Statements":[]}"#;
    harness.aws().pulls["1"].rules.insert("odd-rule".into(), odd.into());
    assert_eq!(required().await, Nullable::Null);
}

#[tokio::test]
async fn the_commits_behind_a_persons_merge_are_listed_with_their_authors_and_parents() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let base = harness.base();
    let (bobs, merge) = {
        let mut aws = harness.aws();
        // Bob's branch from the base, which Carol merges into Milo's.
        let bobs = aws.commit_on(&base, "docs/bob.md", "bob\n");
        let tree = aws.commits[&bobs].clone();
        let merge = aws.commit(tree, "carol-merge", [&ready.head_sha, &bobs]);
        aws.authors.insert(bobs.clone(), "Bob@Example.test");
        aws.authors.insert(merge.clone(), "carol@example.test");
        aws.branches[TASK] = merge.clone();
        (bobs, merge)
    };
    let commit = |sha: &String, email: &str, parents: &[&String]| PullCommit {
        sha: sha.clone(),
        author_email: Some(email.into()),
        parents: Some(parents.iter().map(|parent| (*parent).clone()).collect()),
        ..PullCommit::default()
    };
    let state = harness.review(&ready).await;
    assert!(state.complete);
    assert_eq!(state.head_sha, merge);
    let commits = [
        commit(&merge, "carol@example.test", &[&ready.head_sha, &bobs]),
        commit(&bobs, "bob@example.test", &[&base]),
    ];
    assert_eq!(state.commits, commits);
    // Without a head of Milo's the walk goes on to the merge base.
    let whole = harness.review_of(&ready, &[]).await;
    let ids: Vec<_> = whole.commits.iter().map(|commit| &commit.sha).collect();
    assert_eq!((ids, whole.complete), (vec![&merge, &ready.head_sha, &bobs], true));
}

#[tokio::test]
async fn a_review_whose_commits_or_rule_cannot_all_be_read_is_incomplete() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    harness.aws().pulls["1"].rules.insert(RULE.into(), "{}".into());
    let state = harness.review(&ready).await;
    assert_eq!((state.rule, state.complete), (None, false));
    harness.aws().pulls["1"].rules.clear();
    {
        let mut aws = harness.aws();
        let mut head = ready.head_sha.clone();
        for number in 0..101 {
            head = aws.commit_on(&head, "human.txt", &format!("{number}\n"));
        }
        aws.branches[TASK] = head;
    }
    let long = harness.review(&ready).await;
    assert_eq!((long.commits.len(), long.complete), (100, false));
}

/// What stands behind a parent that is not named was read by nobody, and may be a person's.
#[tokio::test]
async fn a_commit_that_does_not_name_a_parent_leaves_the_review_incomplete() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let (head, base) = (ready.head_sha.clone(), harness.base());
    harness.aws().hook = Some(Box::new(move |_, name, input| {
        let parents = ["", &base];
        let commit = obj! { "commitId" => &head, "parents" => parents };
        (name == "GetCommit" && input.text("commitId") == head).then(|| Ok(obj! { "commit" => commit }.into()))
    }));
    let state = harness.review_of(&ready, &[]).await;
    assert_eq!((state.commits.len(), state.complete), (1, false));
}

#[tokio::test]
async fn an_overridden_rule_is_told_apart_from_one_that_is_met() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.asked(&pull, &request(2, &["alice"])).await;
    harness.aws().overridden = true;
    let overridden = ApprovalRule { overridden: true, ..alices_rule(2.0) };
    assert_eq!(harness.review(&pull).await.rule, Some(overridden));
    harness.aws().failing.insert("EvaluatePullRequestApprovalRules");
    let state = harness.source.review_state(&ctx(), &harness.connection, &credential(), &pull, &[]).await;
    assert_eq!(refusal(state), Code::ProviderUnavailable);
}

#[tokio::test]
async fn only_a_comment_milo_wrote_is_the_tier_comment() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.aws().pulls["1"].comments.push(Comment {
        id: "pasted".into(),
        content: format!("{TIER_COMMENT_MARKER} fake tier low"),
        author: "arn:aws:sts::123456789012:assumed-role/developer/someone".into(),
    });
    assert_eq!(harness.tier_comment(&pull).await.unwrap(), None);
    let body = format!("{TIER_COMMENT_MARKER} Milo");
    let id = harness.upsert(&pull, None, &body).await.unwrap();
    assert_eq!(harness.tier_comment(&pull).await.unwrap(), Some(TierComment { id: id.clone(), body }));

    let next = format!("{TIER_COMMENT_MARKER} Milo again");
    assert_eq!(harness.upsert(&pull, Some(&id), &next).await.unwrap(), id);
    assert_eq!(harness.comments(), [format!("{TIER_COMMENT_MARKER} fake tier low"), next]);
    let posted = harness.sent("PostCommentForPullRequest").len();
    assert_eq!(refusal(harness.upsert(&pull, None, "no marker").await), Code::InvalidInput);
    assert_eq!(harness.sent("PostCommentForPullRequest").len(), posted);
}

#[tokio::test]
async fn a_list_of_comments_that_goes_on_forever_shows_nothing() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.aws().hook = Some(Box::new(|_, name, _| {
        (name == "GetCommentsForPullRequest").then(|| Ok(obj! { "nextToken" => "more" }.into()))
    }));
    assert_eq!(refusal(harness.tier_comment(&pull).await), Code::ProviderUnavailable);
    assert_eq!(harness.sent("GetCommentsForPullRequest").len(), 1000);
}

#[tokio::test]
async fn there_is_no_label_to_change_and_no_merge_to_cancel() {
    let harness = Harness::new();
    let pull = harness.published(&harness.input()).await;
    let calls = harness.call_count();
    let authority = Counted::default();
    let (source, connection, credential) = (&harness.source, &harness.connection, credential());
    let labelled = source.set_tier_label(&ctx(), connection, &credential, &pull, Some(Tier::Low), &authority).await;
    assert_eq!(refusal(labelled), Code::NotReady);
    source.cancel_merge(&ctx(), connection, &credential, &pull, &authority).await.unwrap();
    assert_eq!((authority.count(), harness.call_count()), (0, calls));
}
