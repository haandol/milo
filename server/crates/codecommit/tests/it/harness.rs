//! The adapter wired to AWS in memory, with a connection to its one repository.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use async_trait::async_trait;
use awsconf::Credentials;
use base::Result;
use bytes::Bytes;
use codecommit::Source;
use connectors::source::{Authority, Credential, Port, ProbeResult, PublishInput, Target};
use cstore::{EChangeEncoding, FileChange, Provider, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::Code;
use http::Request;
use jsjson::Object;

use crate::aws::{Aws, Call, EXECUTABLE, NORMAL};
use crate::wire::{DETAIL, serve};

pub const ORIGIN: &str = "https://codecommit.ap-northeast-1.amazonaws.com";
pub const CODEBUILD: &str = "https://codebuild.ap-northeast-1.amazonaws.com";
pub const IAM: &str = "https://iam.amazonaws.com";
pub const ROLE: &str = "arn:aws:iam::123456789012:role/milo-source";

/// The branch of the task that is published.
pub const TASK: &str = "milo/task-1";

/// A commit id that does not exist, which only the permission probes name.
const ZEROS: &str = "0000000000000000000000000000000000000000";

/// The registered CodeBuild project.
pub static CI: LazyLock<[String; 1]> = LazyLock::new(|| ["orders-ci".to_owned()]);

pub struct Harness {
    pub source: Source,
    pub connection: SourceConnection,
    aws: Arc<Mutex<Aws>>,
}

impl Harness {
    pub fn new() -> Harness {
        let text = |path: &str, content: &str| (path.to_owned(), content.as_bytes().to_vec(), NORMAL);
        Harness::with_files([
            text("README.md", "# Orders\n"),
            text("src/order.ts", "export const total = 1\n"),
            ("scripts/run.sh".to_owned(), b"#!/bin/sh\n".to_vec(), EXECUTABLE),
            text(".env", "SECRET=value\n"),
        ])
    }

    pub fn with_files(files: impl IntoIterator<Item = (String, Vec<u8>, &'static str)>) -> Harness {
        let aws = Arc::new(Mutex::new(Aws::new(files)));
        let source = adapter(&aws, &[ORIGIN, CODEBUILD, IAM]);
        let connection = SourceConnection {
            origin: ORIGIN.into(),
            repository: "orders".into(),
            branch: "main".into(),
            repository_id: format!("codecommit:{ORIGIN}:repo-uuid"),
            credential_id: "credential".into(),
            ..SourceConnection::new(Provider::Codecommit)
        };
        Harness { source, connection, aws }
    }

    /// An adapter that may reach only these endpoints.
    pub fn adapter(&self, origins: &[&str]) -> Source {
        adapter(&self.aws, origins)
    }

    pub fn http_client(&self) -> impl httpc::Client + use<> {
        http_client(&self.aws)
    }

    /// The services. The guard must be gone before the adapter calls them.
    pub fn aws(&self) -> MutexGuard<'_, Aws> {
        self.aws.try_lock().expect("another guard is held")
    }

    pub fn base(&self) -> String {
        self.aws().base.clone()
    }

    /// The connection with its registered CI.
    pub fn target(&self) -> Target<'_> {
        Target { connection: &self.connection, required_ci: &*CI }
    }

    pub async fn probe(&self) -> ProbeResult {
        self.source.probe(&ctx(), self.target(), &credential()).await.unwrap()
    }

    /// The candidate of the task as its first publication.
    pub fn input(&self) -> PublishInput {
        PublishInput {
            task_id: "task-1".into(),
            branch: TASK.into(),
            base_sha: self.base(),
            changes: vec![change("src/order.ts", Some("export const total = 2\n")), change("README.md", None)],
            title: "Fix total".into(),
            body: "Correct the total.".into(),
            draft: true,
            ..PublishInput::default()
        }
    }

    pub async fn publish(&self, input: &PublishInput, authority: &dyn Authority) -> Result<RemotePull> {
        self.source.publish(&ctx(), &self.connection, &credential(), input, authority).await
    }

    pub async fn published(&self, input: &PublishInput) -> RemotePull {
        self.publish(input, &Counted::default()).await.unwrap()
    }

    /// The task's pull request, published and no draft.
    pub async fn ready(&self) -> RemotePull {
        self.published(&PublishInput { draft: false, ..self.input() }).await
    }

    /// The pull request as it is now, with the CI of its head.
    pub async fn pull(&self, id: &str) -> RemotePull {
        self.source.pull(&ctx(), self.target(), &credential(), id).await.unwrap()
    }

    pub async fn merge(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<()> {
        self.source.merge(&ctx(), &self.connection, &credential(), pull, &*CI, authority).await
    }

    /// The inputs of the calls with this name, in their order.
    pub fn sent(&self, name: &str) -> Vec<Object> {
        self.aws().calls.iter().filter(|call| call.name == name).map(|call| call.input.clone()).collect()
    }

    pub fn call_count(&self) -> usize {
        self.aws().calls.len()
    }

    /// Forgets the calls so far.
    pub fn forget(&self) {
        self.aws().calls.clear();
    }

    /// The names of the writes to the task's branch and its pull request, without the permission probes.
    pub fn task_writes(&self) -> Vec<String> {
        self.aws().calls.iter().filter(|call| is_task_write(call)).map(|call| call.name.clone()).collect()
    }

    /// The merges that were asked for, without the permission probes.
    pub fn merges(&self) -> Vec<Object> {
        let mut merges = self.sent("MergePullRequestByFastForward");
        merges.retain(|input| input.text("pullRequestId") != "0");
        merges
    }
}

fn adapter(aws: &Arc<Mutex<Aws>>, origins: &[&str]) -> Source {
    let credentials = Credentials::new("AKIAMILO", "milo-secret", None, None, "test");
    let origins = origins.iter().map(|origin| (*origin).to_owned()).collect();
    Source::new(origins, credentials, awsconf::http_client(http_client(aws)))
}

fn http_client(aws: &Arc<Mutex<Aws>>) -> impl httpc::Client + use<> {
    let aws = aws.clone();
    move |request: Request<Bytes>| std::future::ready(serve(&aws, &request))
}

fn is_task_write(call: &Call) -> bool {
    let input = &call.input;
    match call.name.as_str() {
        "CreateUnreferencedMergeCommit" => input.text("sourceCommitSpecifier") != ZEROS,
        "MergeBranchesByFastForward" => {
            input.text("targetBranch") == TASK && input.text("sourceCommitSpecifier") != ZEROS
        }
        "CreateBranch" | "CreateCommit" => input.text("branchName") == TASK,
        "CreatePullRequest" => is_task_pull(input),
        "UpdatePullRequestTitle" | "UpdatePullRequestDescription" => true,
        _ => false,
    }
}

/// Whether the input of `CreatePullRequest` is for the task's branch.
pub fn is_task_pull(input: &Object) -> bool {
    let targets = input.array("targets").unwrap_or_default();
    targets.iter().any(|target| target.as_object().unwrap().text("sourceReference") == TASK)
}

pub fn ctx() -> Ctx {
    Ctx::background()
}

pub fn credential() -> Credential {
    let token = format!(r#"{{"roleArn":"{ROLE}","externalId":"milo-external-id"}}"#);
    Credential { token, username: None }
}

/// A change of a text file; None deletes it.
pub fn change(path: &str, content: Option<&str>) -> FileChange {
    FileChange { path: path.into(), content: content.map(str::to_owned), ..FileChange::new(EChangeEncoding::Utf8) }
}

pub fn guide(content: &str) -> Vec<FileChange> {
    vec![change("docs/guide.md", Some(content))]
}

pub fn paths(pull: &RemotePull) -> Vec<&str> {
    pull.files.iter().map(|file| file.path.as_str()).collect()
}

/// The code of a refusal, which never carries the provider's text.
#[track_caller]
pub fn refusal<T>(answered: Result<T>) -> Code {
    let error = answered.err().expect("a refusal");
    assert!(!format!("{error} {error:?}").contains(DETAIL), "{error:?}");
    domain::code_of(&error)
}

/// An authority that allows every write, or refuses every one, and counts how often it was asked.
#[derive(Default)]
pub struct Counted {
    asked: AtomicUsize,
    refusal: Option<Code>,
}

impl Counted {
    pub fn refusing(code: Code) -> Counted {
        Counted { refusal: Some(code), ..Counted::default() }
    }

    pub fn count(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Authority for Counted {
    async fn check(&self, _: &Ctx) -> Result<()> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.refusal.map_or(Ok(()), |code| Err(code.error()))
    }
}
