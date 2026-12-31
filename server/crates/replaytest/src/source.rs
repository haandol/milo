//! A source provider that answers as recorded.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use connectors::source::{
    Authority, BranchPull, CiFailure, Credential, Port, ProbeResult, PublishInput, ReviewRequest, ReviewerCheck,
    Target, TierComment,
};
use cruntime::RuntimeSnapshot;
use cstore::{Capabilities, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::{Code, PullReviewState};
use futures::future::BoxFuture;
use jsjson::Value;
use reviewtier::Tier;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::{SourceCall, Time};

/// A source provider that answers each question as the recorded provider answered the recorded one, in order, and moves
/// the time to when that answer came. What the service asks in another way than recorded it notes, and it fails a
/// question that was not the next one.
pub struct RecordedSource {
    calls: Vec<SourceCall>,
    time: Time,
    answering: Answering,
    progress: Mutex<Progress>,
}

/// Which recorded call answers a question.
enum Answering {
    /// The next one.
    InOrder,
    /// See [`RecordedSource::in_any_order`].
    InAnyOrder,
    /// See [`RecordedSource::steady`].
    Steadily,
}

/// What a test does while the provider answers.
type During = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
struct Progress {
    /// The places of the recorded calls that were made again.
    made: Vec<usize>,
    differences: Vec<String>,
    during: HashMap<&'static str, During>,
    refusals: HashMap<&'static str, Error>,
}

impl RecordedSource {
    /// A provider that these calls were recorded of, for a context of the test's own.
    pub fn new(calls: Vec<SourceCall>, time: Time) -> RecordedSource {
        RecordedSource { calls, time, answering: Answering::InOrder, progress: Mutex::default() }
    }

    /// The same for calls that only read and may be made side by side: a question is answered by the first recorded call
    /// that asks the same and was not made yet.
    pub fn in_any_order(calls: Vec<SourceCall>, time: Time) -> RecordedSource {
        RecordedSource { answering: Answering::InAnyOrder, ..RecordedSource::new(calls, time) }
    }

    /// A provider for a test that asks in its own order: whatever and however often it is asked, it answers as the first
    /// recorded call of that operation was answered, and `provider_unavailable` when none was. It leaves the time.
    pub fn steady(calls: Vec<SourceCall>, time: Time) -> RecordedSource {
        RecordedSource { answering: Answering::Steadily, ..RecordedSource::new(calls, time) }
    }

    /// Refuses every call of the operation from now on, named as [`SourceCall::operation`] is.
    pub fn refuse(&self, operation: &'static str, refusal: impl Into<Error>) {
        self.progress().refusals.insert(operation, refusal.into());
    }

    /// Runs `race` once: after the provider's side of the next `operation` call, named as [`SourceCall::operation`] is,
    /// and before the service gets its answer.
    pub fn during(&self, operation: &'static str, race: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static) {
        self.progress().during.insert(operation, Box::new(race));
    }

    /// How many recorded calls were made again.
    pub fn made(&self) -> usize {
        self.progress().made.len()
    }

    /// How the calls so far differ from the recorded ones, and whether some of those were not made.
    pub fn differences(&self) -> Vec<String> {
        let progress = self.progress();
        let mut differences = progress.differences.clone();
        if progress.made.len() != self.calls.len() {
            let recorded: Vec<&str> = self.calls.iter().map(|call| &*call.operation).collect();
            differences.push(format!("source: {} calls made of {recorded:?}", progress.made.len()));
        }
        differences
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn answer(&self, operation: &'static str, credential: &Credential, asked: Asked<'_>) -> Result<Value> {
        let answer = self.next(operation, credential, asked);
        let during = self.progress().during.remove(operation);
        if let Some(during) = during {
            during().await;
        }
        answer
    }

    fn next(&self, operation: &'static str, credential: &Credential, asked: Asked<'_>) -> Result<Value> {
        let mut progress = self.progress();
        if let Some(refusal) = progress.refusals.get(operation) {
            return Err(refusal.clone());
        }
        if matches!(self.answering, Answering::Steadily) {
            let mut answered = self.calls.iter().filter(|call| call.failure.is_none());
            let first = answered.find(|call| call.operation == operation).ok_or(Code::ProviderUnavailable)?;
            return Ok(first.answer.clone());
        }
        let waiting = || self.calls.iter().enumerate().filter(|(at, _)| !progress.made.contains(at));
        let mut next = waiting().next();
        if matches!(self.answering, Answering::InAnyOrder) {
            let is_same = |call: &SourceCall| {
                call.operation == operation
                    && call.credential.token == credential.token
                    && asked.difference(call).is_none()
            };
            next = waiting().find(|(_, call)| is_same(call)).or(next);
        }
        let Some((place, call)) = next else {
            return progress.unexpected(format!("source: an extra {operation} call"));
        };
        progress.made.push(place);
        let at = place + 1;
        if call.operation != operation {
            return progress.unexpected(format!("source call {at}: {operation}, recorded {}", call.operation));
        }
        if call.credential.token != credential.token {
            progress.differences.push(format!("source call {at} {operation}: with another credential"));
        }
        if let Some((asked, recorded)) = asked.difference(call) {
            progress.differences.push(format!("source call {at} {operation}: {asked}, recorded {recorded}"));
        }
        self.time.set(call.now);
        match call.failure.as_deref() {
            None => Ok(call.answer.clone()),
            Some("thrown") => Err(Error::msg("the provider failed")),
            Some(code) => Err(Code::parse(code).expect("a recorded failure's code").error()),
        }
    }

    /// Fails a call of an operation that no recording has.
    fn unrecorded<T>(&self, operation: &str) -> Result<T> {
        self.progress().unexpected(format!("source: an unrecorded {operation} call"))
    }
}

impl Progress {
    fn unexpected<T>(&mut self, difference: String) -> Result<T> {
        self.differences.push(difference);
        Err(Error::msg("an unexpected source call"))
    }
}

/// What a service asked, as far as a recorded call is compared with it.
enum Asked<'a> {
    Of(&'a SourceConnection),
    For(&'a [&'a str]),
    /// The first argument alone.
    At(&'a str),
}

impl Asked<'_> {
    /// What was asked and what was recorded, if these differ.
    fn difference(&self, call: &SourceCall) -> Option<(String, String)> {
        let input = |call: &SourceCall| call.input.iter().map(text).collect::<Vec<String>>();
        let (asked, recorded) = match self {
            Asked::Of(connection) => {
                let SourceConnection { origin, repository, branch, provider, .. } = connection;
                let asked = [origin, repository, branch, provider.as_str()].map(str::to_owned).to_vec();
                (
                    asked,
                    ["origin", "repository", "branch", "provider"].map(|key| call.connection.text(key)).to_vec(),
                )
            }
            Asked::For(asked) => (asked.iter().map(ToString::to_string).collect(), input(call)),
            Asked::At(sha) => (vec![(*sha).to_owned()], input(call).into_iter().take(1).collect()),
        };
        (asked != recorded).then(|| (asked.join(" "), recorded.join(" ")))
    }
}

fn text(value: &Value) -> String {
    value.as_js().map(|text| text.lossy().into_owned()).unwrap_or_default()
}

/// A recorded answer of a probe.
pub fn probe_result(answer: Value) -> ProbeResult {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Probed {
        repository_id: String,
        repository: String,
        branch_sha: String,
        clone_url: String,
        capabilities: Capabilities,
        enforced_checks: Vec<String>,
    }
    let Probed { repository_id, repository, branch_sha, clone_url, capabilities, enforced_checks } = read(answer);
    ProbeResult { repository_id, repository, branch_sha, clone_url, capabilities, enforced_checks }
}

pub(crate) fn reviewer_check(answer: Value) -> ReviewerCheck {
    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct Verified {
        identity: String,
        display_name: String,
        person: Option<bool>,
        access: Option<bool>,
        reasons: Vec<String>,
    }
    let Verified { identity, display_name, person, access, reasons } = read(answer);
    ReviewerCheck { identity, display_name, person, access, reasons }
}

pub(crate) fn read<T: DeserializeOwned>(answer: Value) -> T {
    jsjson::from_value(answer).expect("a recorded answer of the operation")
}

#[async_trait]
impl Port for RecordedSource {
    async fn probe(&self, _: &Ctx, target: Target<'_>, credential: &Credential) -> Result<ProbeResult> {
        self.answer("probe", credential, Asked::Of(target.connection)).await.map(probe_result)
    }

    async fn snapshot(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        credential: &Credential,
        sha: &str,
    ) -> Result<RuntimeSnapshot> {
        self.answer("snapshot", credential, Asked::At(sha)).await.map(read)
    }

    async fn contains_commit(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        credential: &Credential,
        version: &str,
        commit: &str,
    ) -> Result<Option<bool>> {
        self.answer("containsCommit", credential, Asked::For(&[version, commit])).await.map(read)
    }

    async fn verify_reviewer(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        credential: &Credential,
        identity: &str,
    ) -> Result<ReviewerCheck> {
        self.answer("verifyReviewer", credential, Asked::For(&[identity])).await.map(reviewer_check)
    }

    async fn pull(&self, _: &Ctx, _: Target<'_>, credential: &Credential, remote_id: &str) -> Result<RemotePull> {
        self.answer("pull", credential, Asked::For(&[remote_id])).await.map(read)
    }

    /// Checks Milo's authority first, as a provider's adapter does right before it sends.
    async fn publish(
        &self,
        ctx: &Ctx,
        _: &SourceConnection,
        credential: &Credential,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        authority.check(ctx).await?;
        self.answer("publish", credential, Asked::For(&[&input.branch, &input.base_sha])).await.map(read)
    }

    async fn find_pull(
        &self,
        _: &Ctx,
        _: Target<'_>,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<RemotePull>> {
        self.answer("findPull", credential, Asked::For(&[branch])).await.map(read)
    }

    async fn read_branch(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        credential: &Credential,
        branch: &str,
    ) -> Result<Option<String>> {
        self.answer("readBranch", credential, Asked::For(&[branch])).await.map(read)
    }

    // No recorded call of these services makes the others.

    async fn branch_pulls(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &str,
    ) -> Result<Vec<BranchPull>> {
        self.unrecorded("branchPulls")
    }

    async fn rerun_checks(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<Vec<String>> {
        self.unrecorded("rerunChecks")
    }

    async fn ci_failures(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<Vec<CiFailure>> {
        self.unrecorded("ciFailures")
    }

    async fn set_tier_label(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<Tier>,
        _: &dyn Authority,
    ) -> Result<()> {
        self.unrecorded("setTierLabel")
    }

    async fn upsert_tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: Option<&str>,
        _: &str,
        _: &dyn Authority,
    ) -> Result<String> {
        self.unrecorded("upsertTierComment")
    }

    async fn review_state(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
    ) -> Result<PullReviewState> {
        self.unrecorded("reviewState")
    }

    async fn request_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &ReviewRequest,
        _: &dyn Authority,
    ) -> Result<()> {
        self.unrecorded("requestReview")
    }

    async fn withdraw_review(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        self.unrecorded("withdrawReview")
    }

    async fn tier_comment(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
    ) -> Result<Option<TierComment>> {
        self.unrecorded("tierComment")
    }

    async fn merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &[String],
        _: &dyn Authority,
    ) -> Result<()> {
        self.unrecorded("merge")
    }

    async fn cancel_merge(
        &self,
        _: &Ctx,
        _: &SourceConnection,
        _: &Credential,
        _: &RemotePull,
        _: &dyn Authority,
    ) -> Result<()> {
        self.unrecorded("cancelMerge")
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
