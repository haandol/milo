//! A session of a connection's role: its clients, and the reads that several operations share.

use aws_sdk_codebuild as codebuild;
use aws_sdk_codecommit::operation::get_merge_conflicts::builders::GetMergeConflictsFluentBuilder;
use aws_sdk_codecommit::primitives::Blob;
use aws_sdk_codecommit::types::{Commit, Difference, FileModeTypeEnum, MergeOptionTypeEnum, PullRequest};
use aws_sdk_codecommit::{Client, config};
use aws_sdk_iam as iam;
use aws_sdk_sts as sts;
use awsconf::{Credentials, ProvideCredentials, SdkConfig, SharedCredentialsProvider};
use base::Result;
use connectors::source::{Credential, Target, check_path};
use cstore::Provider;
use ctx::Ctx;
use domain::{Code, ensure, fail};
use rules::source_providers::code_commit_region;

use crate::calls::{find, read, timed};
use crate::delegation::{Delegation, SESSION_NAME};
use crate::source::Source;

/// How long a session's credentials last. An operation is over long before.
const SESSION_SECONDS: i32 = 900;

/// The global IAM endpoint. It is asked about reviewers only when the operator allowed it.
const IAM_ORIGIN: &str = "https://iam.amazonaws.com";

/// How many pages of a list are read at most. A longer list is an unclear answer.
pub const MAX_PAGES: usize = 1000;

/// The largest file whose content is read for a snapshot or a diff.
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// The Git object id of an empty blob.
const EMPTY_BLOB: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

/// The clients of one session of a connection's role, for one operation on its repository.
pub struct Session<'a> {
    pub target: Target<'a>,
    pub region: &'a str,
    pub codecommit: Client,
    /// None when the operator did not allow the Region's CodeBuild endpoint.
    pub codebuild: Option<codebuild::Client>,
    /// None when the operator did not allow the IAM endpoint.
    pub iam: Option<iam::Client>,
    /// Who CodeCommit names as the author of what this session writes.
    author_arn: Option<String>,
}

impl Source {
    /// Assumes the connection's role for one operation.
    pub(crate) async fn open<'a>(
        &self,
        ctx: &Ctx,
        target: Target<'a>,
        credential: &Credential,
    ) -> Result<Session<'a>> {
        let connection = target.connection;
        ensure(connection.provider == Provider::Codecommit, Code::InvalidInput)?;
        ensure(is_repository_name(&connection.repository), Code::InvalidInput)?;
        let region = code_commit_region(&connection.origin).ok_or(Code::InvalidInput)?;
        ensure(self.allows(&connection.origin), Code::InvalidInput)?;
        let delegation = Delegation::parse(&credential.token).ok_or(Code::NotReady)?;

        let keys = SharedCredentialsProvider::new(self.assume(ctx, region, &delegation).await?);
        let config = self.configuration(region, keys.clone());
        let codecommit = config::Builder::from(&config).endpoint_url(&connection.origin);
        let codebuild_origin = format!("https://codebuild.{region}.amazonaws.com");
        let codebuild = self.allows(&codebuild_origin).then(|| {
            let config = codebuild::config::Builder::from(&config).endpoint_url(codebuild_origin);
            codebuild::Client::from_conf(config.build())
        });
        // The global endpoint takes only requests signed for this Region.
        let iam = self.allows(IAM_ORIGIN).then(|| {
            let config = iam::config::Builder::from(&self.configuration("us-east-1", keys));
            iam::Client::from_conf(config.endpoint_url(IAM_ORIGIN).build())
        });
        Ok(Session {
            target,
            region,
            codecommit: Client::from_conf(codecommit.build()),
            codebuild,
            iam,
            author_arn: delegation.author_arn(),
        })
    }

    fn allows(&self, origin: &str) -> bool {
        self.allowed_origins.iter().any(|allowed| allowed == origin)
    }

    /// The configuration of clients that send every call once.
    fn configuration(&self, region: &str, credentials: impl ProvideCredentials + 'static) -> SdkConfig {
        awsconf::with_attempts(&awsconf::with_credentials(region, credentials, self.http_client.clone()), 1)
    }

    /// The keys of a new session of the role, which the server's own credentials ask for.
    async fn assume(&self, ctx: &Ctx, region: &str, delegation: &Delegation) -> Result<Credentials> {
        let call = sts::Client::new(&self.configuration(region, self.credentials.clone()))
            .assume_role()
            .role_arn(&delegation.role_arn)
            .role_session_name(SESSION_NAME)
            .duration_seconds(SESSION_SECONDS)
            .set_external_id(delegation.external_id.clone());
        let assumed = timed(ctx, call.send()).await.map_err(|failure| failure.of_read())?;
        let keys = assumed.credentials.ok_or(Code::ProviderUnavailable)?;
        let complete = [&keys.access_key_id, &keys.secret_access_key, &keys.session_token];
        ensure(complete.iter().all(|key| !key.is_empty()), Code::ProviderUnavailable)?;
        // The session is not asked for again when it expires: CodeCommit then refuses the call.
        Ok(Credentials::new(
            keys.access_key_id,
            keys.secret_access_key,
            Some(keys.session_token),
            None,
            SESSION_NAME,
        ))
    }
}

/// One version of a file.
#[derive(Clone)]
pub struct FileVersion {
    pub content: Blob,
    pub mode: FileModeTypeEnum,
}

impl Session<'_> {
    pub fn repository(&self) -> &str {
        &self.target.connection.repository
    }

    /// Whether the author CodeCommit names is Milo, that is a session of this connection's role.
    pub fn is_milo(&self, author_arn: Option<&str>) -> bool {
        author_arn.is_some() && author_arn == self.author_arn.as_deref()
    }

    /// The commit a branch points to; None when there is no such branch.
    pub async fn branch_head(&self, ctx: &Ctx, branch: &str) -> Result<Option<String>> {
        let call = self.codecommit.get_branch().repository_name(self.repository()).branch_name(branch);
        let Some(found) = find(ctx, &["BranchDoesNotExistException"], || call.clone().send()).await? else {
            return Ok(None);
        };
        let head = commit_id(found.branch.as_ref().and_then(|branch| branch.commit_id()))?;
        Ok(Some(head.to_owned()))
    }

    /// Asks how `source` merges into `destination`; both are commits or branches.
    pub fn merge_conflicts(
        &self,
        source: &str,
        destination: &str,
        option: MergeOptionTypeEnum,
    ) -> GetMergeConflictsFluentBuilder {
        self.codecommit
            .get_merge_conflicts()
            .repository_name(self.repository())
            .source_commit_specifier(source)
            .destination_commit_specifier(destination)
            .merge_option(option)
    }

    /// Whether `ancestor` is in the history of `head`, so that a branch at it can be fast-forwarded to `head`.
    pub async fn contains(&self, ctx: &Ctx, head: &str, ancestor: &str) -> Result<bool> {
        let call = self.merge_conflicts(head, ancestor, MergeOptionTypeEnum::FastForwardMerge);
        Ok(read(ctx, || call.clone().send()).await?.mergeable)
    }

    /// The pull request with this id; None when there is none.
    pub async fn pull_request(&self, ctx: &Ctx, id: &str) -> Result<Option<PullRequest>> {
        let call = self.codecommit.get_pull_request().pull_request_id(id);
        let found = find(ctx, &["PullRequestDoesNotExistException"], || call.clone().send()).await?;
        Ok(found.and_then(|found| stated(found.pull_request, PullRequest::builder().build())))
    }

    /// The commit with this id; None when the answer has none.
    pub async fn commit(&self, ctx: &Ctx, id: &str) -> Result<Option<Commit>> {
        let call = self.codecommit.get_commit().repository_name(self.repository()).commit_id(id);
        let found = read(ctx, || call.clone().send()).await?;
        Ok(stated(found.commit, Commit::builder().build()))
    }

    pub async fn blob(&self, ctx: &Ctx, id: Option<&str>) -> Result<Blob> {
        let id = id.filter(|id| !id.is_empty()).ok_or(Code::ProviderUnavailable)?;
        let call = self.codecommit.get_blob().repository_name(self.repository()).blob_id(id);
        stated_content(id, read(ctx, || call.clone().send()).await?.content)
    }

    /// Every difference between two commits.
    pub async fn differences(&self, ctx: &Ctx, before: &str, after: &str) -> Result<Vec<Difference>> {
        let call = self
            .codecommit
            .get_differences()
            .repository_name(self.repository())
            .before_commit_specifier(before)
            .after_commit_specifier(after)
            .max_results(100);
        let mut differences = Vec::new();
        let mut token = None;
        for _ in 0..MAX_PAGES {
            let page = read(ctx, || call.clone().set_next_token(token.clone()).send()).await?;
            differences.extend(page.differences.unwrap_or_default());
            token = page.next_token.filter(|token| !token.is_empty());
            if token.is_none() {
                return Ok(differences);
            }
        }
        fail(Code::ProviderUnavailable)
    }

    /// A file as a commit or branch has it; None when it has no such file.
    pub async fn file_version(&self, ctx: &Ctx, commit: &str, path: &str) -> Result<Option<FileVersion>> {
        let call =
            self.codecommit.get_file().repository_name(self.repository()).commit_specifier(commit).file_path(path);
        let missing = ["FileDoesNotExistException", "PathDoesNotExistException"];
        let Some(file) = find(ctx, &missing, || call.clone().send()).await? else { return Ok(None) };
        // The SDK writes this text for a mode that the answer leaves out.
        ensure(!matches!(file.file_mode.as_str(), "" | "no value was set"), Code::ProviderUnavailable)?;
        let content = stated_content(&file.blob_id, file.file_content)?;
        Ok(Some(FileVersion { content, mode: file.file_mode }))
    }
}

/// A required member of an answer; None when the answer leaves it out, which the SDK reads as `nothing`, the member with
/// nothing in it.
pub fn stated<T: PartialEq>(member: Option<T>, nothing: T) -> Option<T> {
    member.filter(|member| *member != nothing)
}

/// The content of a blob. The SDK reads an answer that leaves it out as empty, and a file must not be taken for empty that
/// is not.
fn stated_content(blob_id: &str, content: Blob) -> Result<Blob> {
    ensure(!content.as_ref().is_empty() || blob_id == EMPTY_BLOB, Code::ProviderUnavailable)?;
    Ok(content)
}

fn is_repository_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

/// Whether the text is the id of a CodeCommit commit.
pub fn is_commit_id(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The commit id an answer must state.
pub fn commit_id(value: Option<&str>) -> Result<&str> {
    Ok(value.filter(|id| is_commit_id(id)).ok_or(Code::ProviderUnavailable)?)
}

/// A path an answer must state, relative to the repository's root.
pub fn relative_path(value: Option<&str>) -> Result<String> {
    let path = value.filter(|path| !path.is_empty()).ok_or(Code::ProviderUnavailable)?.trim_start_matches('/');
    check_path(path)?;
    Ok(path.to_owned())
}

/// The branch a reference an answer must state names.
pub fn branch_name(reference: Option<&str>) -> Result<&str> {
    let reference = reference.filter(|reference| !reference.is_empty()).ok_or(Code::ProviderUnavailable)?;
    Ok(reference.strip_prefix("refs/heads/").unwrap_or(reference))
}
