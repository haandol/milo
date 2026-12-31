use async_trait::async_trait;
use base::Result;
use cstore::{CheckResult, FileChange, Run, RunAttempt, RunImprovement, RunKind, RunPullReview, Usage, User};
use ctx::Ctx;
use jsjson::{Raw, Value};
use ports::Lifecycle;

/// A task of one Milo pull request, for the exact remote state it names.
#[derive(Clone, Debug, PartialEq)]
pub struct PullTask {
    pub pull_id: String,
    /// `pull_review`, `pull_check`, `pull_land` or `pull_repair`.
    pub kind: RunKind,
    pub head_sha: String,
    pub base_sha: String,
    pub fingerprint: String,
    /// For a CI repair, the failing required CI as it is recorded.
    pub failures: Option<Vec<Value>>,
}

/// Admits pull request tasks.
#[async_trait]
pub trait PullTaskQueue: Send + Sync {
    /// Records the task as a run on the actor's authority and answers the run as stored.
    async fn enqueue_pull_task(&self, ctx: &Ctx, actor: &User, project_id: &str, task: PullTask) -> Result<Raw>;
}

/// Runs admitted pull request tasks.
#[async_trait]
pub trait PullTaskExecutor: Send + Sync {
    /// Runs one task until the context ends.
    async fn run(&self, ctx: &Ctx, run: &Run, lifecycle: &Lifecycle) -> Result<PullTaskOutcome>;
}

/// What one pull request task answers: evidence recorded on the run, never a decision. The checks, the review, the
/// model, the tool version and the usage are recorded whatever they are; the rest only when the task reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PullTaskOutcome {
    pub checks: Vec<CheckResult>,
    pub pull_review: Option<RunPullReview>,
    pub model: Option<String>,
    pub tool_version: Option<String>,
    pub usage: Option<Usage>,
    pub changes: Option<Vec<FileChange>>,
    pub rounds: Option<f64>,
    pub improvement: Option<RunImprovement>,
    pub attempts: Option<Vec<RunAttempt>>,
}
