use base::Result;
use connectors::source::{Authority, Port};
use cstore::{RemotePull, RemotePullState};
use domain::Code;
use jsjson::obj;

use crate::aws::oid;
use crate::harness::{Counted, Harness, TASK, credential, ctx, refusal};

impl Harness {
    /// The task's pull request with everything a merge needs.
    async fn mergeable(&self) -> RemotePull {
        let ready = self.ready().await;
        self.aws().build("orders-ci", &ready.head_sha, "SUCCEEDED");
        self.pull(&ready.remote_id).await
    }

    async fn close(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<bool> {
        self.source.close_pull(&ctx(), &self.connection, &credential(), pull, authority).await
    }

    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        self.source.contains_commit(&ctx(), &self.connection, &credential(), version, commit).await
    }
}

#[tokio::test]
async fn a_merge_fast_forwards_to_exactly_the_checked_head() {
    let harness = Harness::new();
    let pull = harness.mergeable().await;
    let authority = Counted::default();
    harness.merge(&pull, &authority).await.unwrap();
    let merge = obj! {
        "pullRequestId" => &pull.remote_id,
        "repositoryName" => "orders",
        "sourceCommitId" => &pull.head_sha,
    };
    assert_eq!(harness.merges(), [merge]);
    assert_eq!(authority.count(), 1);
    assert_eq!(harness.aws().branch("main"), Some(&*pull.head_sha));
    assert_eq!(harness.aws().pulls[&pull.remote_id].merged.as_ref(), Some(&pull.head_sha));
}

#[tokio::test]
async fn the_merge_commit_is_stated_once_the_pull_request_landed() {
    let harness = Harness::new();
    let open = harness.mergeable().await;
    assert_eq!((open.state, &open.merge_commit_sha), (RemotePullState::Open, &None));
    harness.merge(&open, &Counted::default()).await.unwrap();
    let merged = harness.pull(&open.remote_id).await;
    assert_eq!((merged.state, merged.merge_commit_sha), (RemotePullState::Merged, Some(open.head_sha)));
}

#[tokio::test]
async fn a_version_contains_a_commit_exactly_when_it_can_be_fast_forwarded_to() {
    let harness = Harness::new();
    let (head, base) = (harness.ready().await.head_sha, harness.base());
    let unknown = oid("never-pushed");
    harness.forget();
    assert_eq!(harness.contains(&head, &base).await.unwrap(), Some(true));
    assert_eq!(harness.contains(&base, &head).await.unwrap(), Some(false));
    assert_eq!(harness.contains(&head, &head).await.unwrap(), Some(true));
    assert_eq!(harness.contains(&head, &unknown).await.unwrap(), None);
    let asked = [(&base, &head), (&head, &base), (&unknown, &head)].map(|(destination, source)| {
        obj! {
            "destinationCommitSpecifier" => destination,
            "mergeOption" => "FAST_FORWARD_MERGE",
            "repositoryName" => "orders",
            "sourceCommitSpecifier" => source,
        }
    });
    assert_eq!(harness.sent("GetMergeConflicts"), asked);
    assert_eq!(refusal(harness.contains("main", &base).await), Code::InvalidInput);
    harness.aws().failing.insert("GetMergeConflicts");
    assert_eq!(refusal(harness.contains(&head, &base).await), Code::ProviderUnavailable);
}

#[tokio::test]
async fn nothing_is_merged_unless_every_condition_is_observed_to_hold() {
    let harness = Harness::new();
    let ready = harness.ready().await;
    let (id, head) = (ready.remote_id.as_str(), ready.head_sha.as_str());
    let authority = Counted::default();
    let attempt = async || refusal(harness.merge(&harness.pull(id).await, &authority).await);
    // The head has no build yet.
    assert_eq!(attempt().await, Code::NotReady);
    harness.aws().build("orders-ci", head, "FAILED");
    assert_eq!(attempt().await, Code::NotReady);
    harness.aws().build("orders-ci", head, "SUCCEEDED");
    for (approved, overridden) in [(true, true), (false, false)] {
        harness.aws().approved = approved;
        harness.aws().overridden = overridden;
        assert_eq!(attempt().await, Code::NotReady);
    }
    harness.aws().approved = true;
    harness.aws().denied.insert("MergePullRequestByFastForward");
    assert_eq!(attempt().await, Code::NotReady);
    harness.aws().denied.clear();
    harness.aws().failing.insert("EvaluatePullRequestApprovalRules");
    assert_eq!(attempt().await, Code::NotReady);
    harness.aws().failing.clear();
    harness.aws().failing.insert("GetMergeConflicts");
    assert_eq!(attempt().await, Code::Conflict);
    harness.aws().failing.clear();

    // A person pushes to the branch after the pull request was read.
    let observed = harness.pull(id).await;
    {
        let mut aws = harness.aws();
        let pushed = aws.commit_on(head, "extra.txt", "human\n");
        aws.branches[TASK] = pushed;
    }
    assert_eq!(refusal(harness.merge(&observed, &authority).await), Code::Conflict);
    harness.aws().branches[TASK] = head.to_owned();
    // The target moves: the checked commit is no fast-forward of it any more.
    harness.aws().land("x", "x");
    assert_eq!(attempt().await, Code::Conflict);
    assert_eq!(refusal(harness.merge(&observed, &authority).await), Code::Conflict);

    let elsewhere = RemotePull { base_branch: "release".into(), ..observed };
    assert_eq!(refusal(harness.merge(&elsewhere, &authority).await), Code::Conflict);
    assert_eq!((authority.count(), harness.merges().len()), (0, 0));
    assert_eq!(harness.aws().pulls[id].merged, None);
}

#[tokio::test]
async fn approvals_of_an_unnamed_revision_are_unknown() {
    let harness = Harness::new();
    let ready = harness.mergeable().await;
    harness.aws().hook = Some(Box::new(|aws, name, input| {
        (name == "GetPullRequest").then(|| {
            let mut answer = aws.answer(name, input)?;
            answer.as_object_mut().unwrap().object_mut("pullRequest").unwrap().delete("revisionId");
            Ok(answer)
        })
    }));
    harness.forget();
    let pull = harness.pull(&ready.remote_id).await;
    assert_eq!(pull.approvals_satisfied, None);
    let authority = Counted::default();
    assert_eq!(refusal(harness.merge(&pull, &authority).await), Code::NotReady);
    assert_eq!(harness.sent("EvaluatePullRequestApprovalRules"), []);
    assert_eq!((authority.count(), harness.merges().len()), (0, 0));
}

#[tokio::test]
async fn a_draft_and_a_replaced_repository_are_not_merged() {
    let mut harness = Harness::new();
    let draft = harness.published(&harness.input()).await;
    harness.aws().build("orders-ci", &draft.head_sha, "SUCCEEDED");
    let authority = Counted::default();
    assert_eq!(refusal(harness.merge(&harness.pull("1").await, &authority).await), Code::Conflict);
    harness.aws().pulls["1"].title = "Fix total".into();
    let ready = harness.pull("1").await;
    harness.connection.repository_id.push_str("-replaced");
    assert_eq!(refusal(harness.merge(&ready, &authority).await), Code::Conflict);
    assert_eq!((authority.count(), harness.merges().len()), (0, 0));
}

#[tokio::test]
async fn a_lost_answer_of_a_merge_is_unknown_and_the_merge_is_sent_once() {
    let harness = Harness::new();
    let pull = harness.mergeable().await;
    // The permission probe is answered and not lost, for it is refused.
    harness.aws().lost.insert("MergePullRequestByFastForward");
    assert_eq!(refusal(harness.merge(&pull, &Counted::default()).await), Code::OutcomeUnknown);
    assert_eq!(harness.merges().len(), 1);
    assert_eq!(harness.pull(&pull.remote_id).await.state, RemotePullState::Merged);
}

#[tokio::test]
async fn closing_ends_the_pull_request_unmerged_and_deletes_its_branch() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let authority = Counted::default();
    assert!(harness.close(&pull, &authority).await.unwrap());
    assert_eq!(authority.count(), 2);
    assert!(harness.merges().is_empty());
    let closed = obj! { "pullRequestId" => &pull.remote_id, "pullRequestStatus" => "CLOSED" };
    assert_eq!(harness.sent("UpdatePullRequestStatus"), [closed]);
    let aws = harness.aws();
    assert_eq!((aws.pulls[&pull.remote_id].status, &aws.pulls[&pull.remote_id].merged), ("CLOSED", &None));
    assert_eq!((aws.branch(TASK), aws.branch("main")), (None, Some(&*aws.base)));
}

#[tokio::test]
async fn closing_again_writes_only_what_is_left_and_keeps_a_branch_that_moved() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    let writes = || (harness.sent("UpdatePullRequestStatus").len(), harness.sent("DeleteBranch").len());
    let moved = harness.aws().commit_on(&pull.head_sha, "human.txt", "human\n");
    harness.aws().branches[TASK] = moved.clone();
    assert!(!harness.close(&pull, &Counted::default()).await.unwrap());
    assert_eq!((writes(), harness.aws().branch(TASK)), ((1, 0), Some(&*moved)));

    harness.forget();
    harness.aws().branches[TASK] = pull.head_sha.clone();
    assert!(harness.close(&pull, &Counted::default()).await.unwrap());
    assert_eq!(writes(), (0, 1));

    harness.forget();
    assert!(harness.close(&pull, &Counted::default()).await.unwrap());
    assert_eq!(writes(), (0, 0));
}

#[tokio::test]
async fn a_merged_pull_request_is_not_closed_and_keeps_its_branch() {
    let harness = Harness::new();
    let pull = harness.mergeable().await;
    harness.merge(&pull, &Counted::default()).await.unwrap();
    assert_eq!(refusal(harness.close(&pull, &Counted::default()).await), Code::Conflict);
    assert!(harness.aws().branch(TASK).is_some());
}

#[tokio::test]
async fn a_close_that_is_denied_or_lacks_authority_changes_nothing() {
    let harness = Harness::new();
    let pull = harness.ready().await;
    harness.aws().denied.insert("UpdatePullRequestStatus");
    assert_eq!(refusal(harness.close(&pull, &Counted::default()).await), Code::ProviderDenied);
    harness.aws().denied.clear();
    harness.forget();
    assert_eq!(refusal(harness.close(&pull, &Counted::refusing(Code::Forbidden)).await), Code::Forbidden);
    assert!(harness.sent("UpdatePullRequestStatus").is_empty());
    let unknown = RemotePull { remote_id: "7".into(), ..pull };
    assert_eq!(refusal(harness.close(&unknown, &Counted::default()).await), Code::NotFound);
    assert_eq!(harness.aws().pulls["1"].status, "OPEN");
    assert!(harness.aws().branch(TASK).is_some());
}
