use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{ApprovalRule, PullCommit, PullReview, PullReviewState, ReviewStatus};
use jsjson::{Object, Value, obj};
use reviewtier::Tier;
use serde::Serialize;

use super::Recording;
use crate::source::{probe_result, read, reviewer_check};

fn json(value: &(impl Serialize + ?Sized)) -> Value {
    jsjson::to_value(value).expect("a contract value")
}

fn publication(input: &PublishInput) -> Object {
    let mut publication = obj! {
        "taskId" => &input.task_id, "branch" => &input.branch, "baseSha" => &input.base_sha,
        "expectedHead" => Value::or_null(input.expected_head.as_ref()), "changes" => json(&input.changes),
        "title" => &input.title, "body" => &input.body, "draft" => input.draft,
    };
    if let Some(pull) = &input.expected_pull {
        publication.set("expectedPull", pull);
    }
    publication
}

/// A review request; `announce` is there only when it is not wanted.
fn review_request(request: &ReviewRequest) -> Object {
    let reviewers = request.reviewers.iter();
    let reviewers = reviewers.map(|reviewer| {
        obj! { "identity" => &reviewer.identity, "displayName" => &reviewer.display_name }
    });
    let mut asked = obj! { "required" => request.required, "reviewers" => reviewers.collect::<Value>() };
    if !request.announce {
        asked.set("announce", false);
    }
    asked
}

fn branch_pull(answer: &Value) -> BranchPull {
    let pull = answer.as_object().expect("a recorded pull request of a branch");
    BranchPull { remote_id: pull.text("remoteId"), milo: pull.truthy("milo") }
}

fn ci_failure(answer: &Value) -> CiFailure {
    let failure = answer.as_object().expect("a recorded failure of a check");
    CiFailure { name: failure.text("name"), text: failure.text("text") }
}

fn tier_comment(answer: &Object) -> TierComment {
    TierComment { id: answer.text("id"), body: answer.text("body") }
}

fn review_state(answer: &Value) -> PullReviewState {
    let state = answer.as_object().expect("a recorded review state");
    let optional = |object: &Object, key: &str| object.string(key).map(ToString::to_string);
    let review = |review: &Object| PullReview {
        identity: review.text("identity"),
        state: ReviewStatus::parse(&review.text("state")).expect("a recorded review's state"),
        sha: optional(review, "sha"),
        bot: review.truthy("bot"),
    };
    let commit = |commit: &Object| PullCommit {
        sha: commit.text("sha"),
        author_identity: optional(commit, "authorIdentity"),
        author_email: optional(commit, "authorEmail"),
        bot: commit.truthy("bot"),
        parents: commit.array("parents").map(texts),
    };
    let rule = |rule: &Object| ApprovalRule {
        required: rule.number("required").unwrap_or_default(),
        members: rule.array("members").map(texts).unwrap_or_default(),
        overridden: rule.truthy("overridden"),
    };
    PullReviewState {
        head_sha: state.text("headSha"),
        reviews: objects(state, "reviews").map(review).collect(),
        commits: objects(state, "commits").map(commit).collect(),
        requested: state.array("requested").map(texts).unwrap_or_default(),
        rule: state.object("rule").map(rule),
        complete: state.truthy("complete"),
    }
}

fn objects<'a>(object: &'a Object, key: &str) -> impl Iterator<Item = &'a Object> {
    object.array(key).unwrap_or_default().iter().filter_map(Value::as_object)
}

fn texts(values: &[Value]) -> Vec<String> {
    values.iter().filter_map(Value::as_js).map(ToString::to_string).collect()
}

/// The recorded answers of a source provider.
#[async_trait]
impl Port for Recording {
    async fn probe(&self, ctx: &Ctx, _: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        self.answer(ctx, "probe", vec![], None).await.map(probe_result)
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.answer(ctx, "snapshot", vec![sha.into()], None).await.map(read)
    }

    async fn pull(&self, ctx: &Ctx, _: Target<'_>, _: &Credential, remote_id: &str) -> Result<RemotePull> {
        self.answer(ctx, "pull", vec![remote_id.into()], None).await.map(read)
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        _: Target<'_>,
        _: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.answer(ctx, "findPull", vec![branch.into()], None).await.map(read)
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        let answer = self.answer(ctx, "branchPulls", vec![branch.into()], None).await?;
        Ok(answer.as_array().unwrap_or_default().iter().map(branch_pull).collect())
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.answer(ctx, "readBranch", vec![branch.into()], None).await.map(read)
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.answer(ctx, "containsCommit", vec![version.into(), commit.into()], None).await.map(read)
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.answer(ctx, "verifyReviewer", vec![identity.into()], None).await.map(reviewer_check)
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        self.answer(ctx, "publish", vec![publication(input).into()], Some(authority)).await.map(read)
    }

    async fn rerun_checks(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        self.answer(ctx, "rerunChecks", vec![json(pull), json(names)], Some(authority)).await.map(read)
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        let answer = self.answer(ctx, "ciFailures", vec![json(pull), json(names)], None).await?;
        Ok(answer.as_array().unwrap_or_default().iter().map(ci_failure).collect())
    }

    async fn set_tier_label(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()> {
        let tier = Value::or_null(tier.map(Tier::as_str));
        self.answer(ctx, "setTierLabel", vec![json(pull), tier], Some(authority)).await.map(drop)
    }

    async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        let input = vec![json(pull), Value::or_null(comment_id), body.into()];
        self.answer(ctx, "upsertTierComment", input, Some(authority)).await.map(read)
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        let answer = self.answer(ctx, "reviewState", vec![json(pull), json(milo_heads)], None).await?;
        Ok(review_state(&answer))
    }

    async fn request_review(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        let input = vec![json(pull), review_request(request).into()];
        self.answer(ctx, "requestReview", input, Some(authority)).await.map(drop)
    }

    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.answer(ctx, "withdrawReview", vec![json(pull), json(identities)], Some(authority)).await.map(drop)
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        let answer = self.answer(ctx, "tierComment", vec![json(pull)], None).await?;
        Ok(answer.as_object().map(tier_comment))
    }

    async fn merge(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        required_ci: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.answer(ctx, "merge", vec![json(pull), json(required_ci)], Some(authority)).await.map(drop)
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.answer(ctx, "cancelMerge", vec![json(pull)], Some(authority)).await.map(drop)
    }

    async fn close_pull(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &dyn Authority,
    ) -> Result<bool> {
        self.unrecorded("closePull")
    }
}
