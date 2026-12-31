use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::Result;
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{ApprovalRule, Code, PullCommit, PullReview, PullReviewState, ReviewStatus, fail};
use jsjson::{Object, Value, obj};
use replaytest::probe_result;
use reviewtier::Tier;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::Hook;

/// A question to the source provider.
#[derive(Clone)]
pub struct SourceQuestion {
    pub ctx: Ctx,
    /// The name of the operation as the recordings have it, such as `containsCommit`.
    pub operation: &'static str,
    pub connection: SourceConnection,
    /// The arguments after the connection and the credential, as their JSON.
    pub input: Vec<Value>,
}

impl SourceQuestion {
    /// The argument at `at`, which is a text; empty for any other.
    pub fn text(&self, at: usize) -> String {
        self.input.get(at).and_then(Value::as_js).map(ToString::to_string).unwrap_or_default()
    }

    /// The argument at `at` as the contract's type.
    pub fn read<T: DeserializeOwned>(&self, at: usize) -> T {
        read(self.input[at].clone())
    }
}

/// A source provider that answers each operation as the test set it, and `provider_unavailable` otherwise. An answer is the
/// JSON of what the operation answers, as the recordings keep it. A write is refused while Milo's authority for it is.
#[derive(Default)]
pub struct FakeSource {
    asked: Mutex<Vec<SourceQuestion>>,
    answers: Mutex<HashMap<&'static str, Arc<Hook<SourceQuestion, Value>>>>,
    /// Runs before Milo's authority for a write is checked, by the write's operation.
    pub writing: Hook<&'static str, ()>,
}

/// The operations of a source provider, by the names of the recordings.
pub const SOURCE_OPERATIONS: [&str; 20] = [
    "probe",
    "snapshot",
    "pull",
    "findPull",
    "branchPulls",
    "readBranch",
    "containsCommit",
    "verifyReviewer",
    "publish",
    "rerunChecks",
    "ciFailures",
    "setTierLabel",
    "upsertTierComment",
    "reviewState",
    "requestReview",
    "withdrawReview",
    "tierComment",
    "merge",
    "cancelMerge",
    "closePull",
];

impl FakeSource {
    pub fn new() -> FakeSource {
        FakeSource::default()
    }

    /// The hook that answers the operation, one of [`SOURCE_OPERATIONS`].
    pub fn on(&self, operation: &str) -> Arc<Hook<SourceQuestion, Value>> {
        let known = SOURCE_OPERATIONS.into_iter().find(|known| *known == operation);
        let operation = known.unwrap_or_else(|| panic!("no source operation {operation}"));
        self.answers.lock().unwrap_or_else(PoisonError::into_inner).entry(operation).or_default().clone()
    }

    fn questions(&self) -> MutexGuard<'_, Vec<SourceQuestion>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The questions so far, in order, but for writes that were refused.
    pub fn asked(&self) -> Vec<SourceQuestion> {
        self.questions().clone()
    }

    /// Their operations.
    pub fn operations(&self) -> Vec<&'static str> {
        self.questions().iter().map(|question| question.operation).collect()
    }

    async fn ask(
        &self,
        ctx: &Ctx,
        operation: &'static str,
        connection: &SourceConnection,
        input: Vec<Value>,
    ) -> Result<Value> {
        let question = SourceQuestion { ctx: ctx.clone(), operation, connection: connection.clone(), input };
        self.questions().push(question.clone());
        match self.on(operation).asked(|| question) {
            Some(answer) => answer.await,
            None => fail(Code::ProviderUnavailable),
        }
    }

    async fn write(
        &self,
        ctx: &Ctx,
        operation: &'static str,
        connection: &SourceConnection,
        input: Vec<Value>,
        authority: &dyn Authority,
    ) -> Result<Value> {
        if let Some(writing) = self.writing.asked(|| operation) {
            writing.await?;
        }
        authority.check(ctx).await?;
        self.ask(ctx, operation, connection, input).await
    }
}

/// The JSON of a contract value, such as an answer of a [`FakeSource`].
pub fn json(value: &(impl Serialize + ?Sized)) -> Value {
    jsjson::to_value(value).expect("a contract value")
}

/// The contract value a JSON is, such as a recorded answer.
pub fn read<T: DeserializeOwned>(value: Value) -> T {
    jsjson::from_value(value).expect("the JSON of a contract value")
}

fn publication(input: &PublishInput) -> Value {
    let publication = obj! {
        "taskId" => &input.task_id, "branch" => &input.branch, "baseSha" => &input.base_sha,
        "expectedHead" => Value::or_null(input.expected_head.as_ref()), "changes" => json(&input.changes),
        "title" => &input.title, "body" => &input.body, "draft" => input.draft,
        "expectedPull" => Value::or_null(input.expected_pull.as_ref()),
    };
    publication.into()
}

fn review_request(request: &ReviewRequest) -> Value {
    let reviewers = request.reviewers.iter();
    let reviewers = reviewers.map(|reviewer| {
        obj! { "identity" => &reviewer.identity, "displayName" => &reviewer.display_name }
    });
    let asked = obj! {
        "required" => request.required, "reviewers" => reviewers.collect::<Value>(), "announce" => request.announce,
    };
    asked.into()
}

fn object(value: &Value) -> &Object {
    value.as_object().expect("an object of the source provider's answer")
}

fn objects(value: &Value) -> impl Iterator<Item = &Object> {
    value.as_array().unwrap_or_default().iter().map(object)
}

fn optional(object: &Object, key: &str) -> Option<String> {
    object.string(key).map(ToString::to_string)
}

fn texts(object: &Object, key: &str) -> Option<Vec<String>> {
    let texts = object.array(key)?.iter().filter_map(Value::as_js);
    Some(texts.map(ToString::to_string).collect())
}

fn reviewer_check(answer: &Value) -> ReviewerCheck {
    let check = object(answer);
    ReviewerCheck {
        identity: check.text("identity"),
        display_name: check.text("displayName"),
        person: check.bool("person"),
        access: check.bool("access"),
        reasons: texts(check, "reasons").unwrap_or_default(),
    }
}

fn review_state(answer: &Value) -> PullReviewState {
    let state = object(answer);
    let review = |review: &Object| PullReview {
        identity: review.text("identity"),
        state: ReviewStatus::parse(&review.text("state")).expect("a review's state"),
        sha: optional(review, "sha"),
        bot: review.truthy("bot"),
    };
    let commit = |commit: &Object| PullCommit {
        sha: commit.text("sha"),
        author_identity: optional(commit, "authorIdentity"),
        author_email: optional(commit, "authorEmail"),
        bot: commit.truthy("bot"),
        parents: texts(commit, "parents"),
    };
    let rule = |rule: &Object| ApprovalRule {
        required: rule.number("required").unwrap_or_default(),
        members: texts(rule, "members").unwrap_or_default(),
        overridden: rule.truthy("overridden"),
    };
    PullReviewState {
        head_sha: state.text("headSha"),
        reviews: objects(state.member("reviews")).map(review).collect(),
        commits: objects(state.member("commits")).map(commit).collect(),
        requested: texts(state, "requested").unwrap_or_default(),
        rule: state.object("rule").map(rule),
        complete: state.truthy("complete"),
    }
}

#[async_trait]
impl Port for FakeSource {
    async fn probe(&self, ctx: &Ctx, target: Target<'_>, _: &Credential) -> Result<ProbeResult> {
        self.ask(ctx, "probe", target.connection, vec![]).await.map(probe_result)
    }

    async fn snapshot(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.ask(ctx, "snapshot", connection, vec![sha.into()]).await.map(read)
    }

    async fn pull(&self, ctx: &Ctx, target: Target<'_>, _: &Credential, remote_id: &str) -> Result<RemotePull> {
        self.ask(ctx, "pull", target.connection, vec![remote_id.into()]).await.map(read)
    }

    async fn find_pull(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        _: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.ask(ctx, "findPull", target.connection, vec![branch.into()]).await.map(read)
    }

    async fn branch_pulls(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Vec<BranchPull>> {
        let answer = self.ask(ctx, "branchPulls", connection, vec![branch.into()]).await?;
        let pull = |pull: &Object| BranchPull { remote_id: pull.text("remoteId"), milo: pull.truthy("milo") };
        Ok(objects(&answer).map(pull).collect())
    }

    async fn read_branch(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.ask(ctx, "readBranch", connection, vec![branch.into()]).await.map(read)
    }

    async fn contains_commit(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.ask(ctx, "containsCommit", connection, vec![version.into(), commit.into()]).await.map(read)
    }

    async fn verify_reviewer(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        let answer = self.ask(ctx, "verifyReviewer", connection, vec![identity.into()]).await?;
        Ok(reviewer_check(&answer))
    }

    async fn publish(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        self.write(ctx, "publish", connection, vec![publication(input)], authority).await.map(read)
    }

    async fn rerun_checks(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        names: &[String],
        authority: &dyn Authority,
    ) -> Result<Vec<String>> {
        self.write(ctx, "rerunChecks", connection, vec![json(pull), json(names)], authority).await.map(read)
    }

    async fn ci_failures(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        names: &[String],
    ) -> Result<Vec<CiFailure>> {
        let answer = self.ask(ctx, "ciFailures", connection, vec![json(pull), json(names)]).await?;
        let failure = |failure: &Object| CiFailure { name: failure.text("name"), text: failure.text("text") };
        Ok(objects(&answer).map(failure).collect())
    }

    async fn set_tier_label(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        tier: Option<Tier>,
        authority: &dyn Authority,
    ) -> Result<()> {
        let input = vec![json(pull), Value::or_null(tier.map(Tier::as_str))];
        self.write(ctx, "setTierLabel", connection, input, authority).await.map(drop)
    }

    async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        comment_id: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        let input = vec![json(pull), Value::or_null(comment_id), body.into()];
        self.write(ctx, "upsertTierComment", connection, input, authority).await.map(read)
    }

    async fn review_state(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        milo_heads: &[String],
    ) -> Result<PullReviewState> {
        let answer = self.ask(ctx, "reviewState", connection, vec![json(pull), json(milo_heads)]).await?;
        Ok(review_state(&answer))
    }

    async fn request_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        let input = vec![json(pull), review_request(request)];
        self.write(ctx, "requestReview", connection, input, authority).await.map(drop)
    }

    async fn withdraw_review(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        identities: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        let input = vec![json(pull), json(identities)];
        self.write(ctx, "withdrawReview", connection, input, authority).await.map(drop)
    }

    async fn tier_comment(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
    ) -> Result<Option<TierComment>> {
        let answer = self.ask(ctx, "tierComment", connection, vec![json(pull)]).await?;
        let comment = answer.as_object();
        Ok(comment.map(|comment| TierComment { id: comment.text("id"), body: comment.text("body") }))
    }

    async fn merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        required_ci: &[String],
        authority: &dyn Authority,
    ) -> Result<()> {
        self.write(ctx, "merge", connection, vec![json(pull), json(required_ci)], authority).await.map(drop)
    }

    async fn cancel_merge(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.write(ctx, "cancelMerge", connection, vec![json(pull)], authority).await.map(drop)
    }

    async fn close_pull(
        &self,
        ctx: &Ctx,
        connection: &SourceConnection,
        _: &Credential,
        pull: &RemotePull,
        authority: &dyn Authority,
    ) -> Result<bool> {
        self.write(ctx, "closePull", connection, vec![json(pull)], authority).await.map(read)
    }
}
