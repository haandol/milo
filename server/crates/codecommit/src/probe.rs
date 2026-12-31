//! What a connection can do, established from CodeCommit's own answers.

use aws_sdk_codecommit::types::{DeleteFileEntry, Target};
use base::Result;
use connectors::source::ProbeResult;
use connectors::values::provider_url;
use cstore::{Capabilities, CapabilitiesMergeStrategy, Nullable};
use ctx::Ctx;
use domain::{Code, code_of, ensure};

use crate::approval_rules::Approvers;
use crate::calls::{authorized, find, read};
use crate::session::Session;

/// A commit id that cannot exist.
pub const NO_COMMIT: &str = "0000000000000000000000000000000000000000";

/// A second one, for a probe that would be refused for naming the same commit twice.
const NO_OTHER_COMMIT: &str = "0000000000000000000000000000000000000001";

/// A pull request id that cannot exist.
const NO_PULL: &str = "0";

const NO_SUCH_PULL: &[&str] = &["PullRequestDoesNotExistException"];

/// The approval rule the probes name. No pull request has it.
const PROBE_RULE: &str = "milo-probe";

/// The title and the comment the probes would write.
const PROBE_TEXT: &str = "Milo capability probe";

/// Several permissions as one: false when any is refused, None when none is but one is unknown.
fn all(permissions: &[Option<bool>]) -> Option<bool> {
    if permissions.contains(&Some(false)) {
        return Some(false);
    }
    (!permissions.contains(&None)).then_some(true)
}

/// Why a permission is not confirmed; None when it is.
fn unconfirmed(permission: Option<bool>, refused: &str, unclear: &str) -> Option<String> {
    match permission {
        Some(true) => None,
        Some(false) => Some(refused.into()),
        None => Some(unclear.into()),
    }
}

/// A name nothing has yet.
fn unused_name() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

impl Session<'_> {
    /// Establishes each capability of the connection: from the refusals of writes that cannot succeed, and CI from the
    /// registered CodeBuild projects.
    pub async fn probe(&self, ctx: &Ctx) -> Result<ProbeResult> {
        let connection = self.target.connection;
        let call = self.codecommit.get_repository().repository_name(self.repository());
        let found = find(ctx, &["RepositoryDoesNotExistException"], || call.clone().send()).await?;
        let metadata = found.ok_or(Code::NotFound)?.repository_metadata.ok_or(Code::ProviderUnavailable)?;
        let stated = |text: Option<String>| text.filter(|text| !text.is_empty()).ok_or(Code::ProviderUnavailable);
        let id = stated(metadata.repository_id)?;
        let clone_url = stated(metadata.clone_url_http)?;
        ensure(metadata.repository_name.as_deref() == Some(self.repository()), Code::ProviderUnavailable)?;
        let branch_sha = self.branch_head(ctx, &connection.branch).await?.ok_or(Code::NotReady)?;

        let read = self.can_read(ctx, &branch_sha).await;
        let publish = self.can_publish(ctx).await?;
        let fast_forward = self.can_fast_forward(ctx).await;
        let review = self.can_review(ctx).await;
        let mut reasons =
            vec!["CodeCommit은 PR 라벨을 지원하지 않아 리뷰 등급을 PR 코멘트로만 표시합니다.".to_owned()];
        let checks = self.can_read_builds(ctx, &mut reasons).await;
        reasons.extend(unconfirmed(
            read,
            "위임된 역할에 코드 읽기 권한이 없습니다.",
            "코드 읽기 권한을 확인하지 못했습니다.",
        ));
        reasons.extend(unconfirmed(
            publish,
            "위임된 역할에 브랜치·커밋·PR 작성 권한이 없습니다.",
            "PR 작성 권한을 조회로 확인하지 못했습니다.",
        ));
        reasons.extend(unconfirmed(
            review,
            "위임된 역할에 승인 규칙 관리·승인 상태 조회·코멘트 권한이 없습니다.",
            "승인 규칙 관리·승인 상태 조회·코멘트 권한을 조회로 확인하지 못했습니다.",
        ));
        reasons.extend(unconfirmed(
            fast_forward,
            "위임된 역할에 PR fast-forward 병합 권한이 없습니다.",
            "PR fast-forward 병합 권한을 조회로 확인하지 못했습니다.",
        ));
        if fast_forward == Some(true) && checks != Some(true) {
            reasons.push(
                "병합 권한은 확인했지만 필수 CodeBuild 결과를 확인할 수 없어 조건부 병합을 사용하지 않습니다."
                    .into(),
            );
        }
        // A fast-forward merges exactly the commit whose CodeBuild result was read, so merging takes both.
        let merge = all(&[fast_forward, checks]);
        Ok(ProbeResult {
            repository_id: format!("codecommit:{}:{id}", connection.origin),
            repository: self.repository().into(),
            branch_sha,
            clone_url: provider_url(&clone_url.into())?,
            capabilities: Capabilities {
                read,
                publish,
                checks,
                review: Nullable::or_null(review),
                merge,
                merge_strategy: (merge == Some(true)).then_some(CapabilitiesMergeStrategy::FastForward),
                reasons,
            },
            enforced_checks: Vec::new(),
        })
    }

    async fn can_read(&self, ctx: &Ctx, commit: &str) -> Option<bool> {
        let call = self
            .codecommit
            .get_folder()
            .repository_name(self.repository())
            .commit_specifier(commit)
            .folder_path("/");
        match read(ctx, || call.clone().send()).await {
            Ok(root) => (root.commit_id == commit).then_some(true),
            Err(error) => (code_of(&error) == Code::ProviderDenied).then_some(false),
        }
    }

    /// Whether the role may make a branch, a commit and a pull request. The branch and the commit go to a work branch that
    /// does not exist, never to the base branch: the role is refused every write to a branch other than Milo's work
    /// branches, so a probe on the base would read as no permission to publish.
    async fn can_publish(&self, ctx: &Ctx) -> Result<Option<bool>> {
        let (client, repository) = (&self.codecommit, self.repository());
        let branch = || Ok::<_, base::Error>(format!("milo/probe-{}", unused_name()?));

        let call = client.create_branch().repository_name(repository).branch_name(branch()?).commit_id(NO_COMMIT);
        let create_branch = authorized(ctx, &["CommitDoesNotExistException"], call.send()).await;

        let file = DeleteFileEntry::builder().file_path(format!(".milo-probe-{}", unused_name()?)).build()?;
        let call = client
            .create_commit()
            .repository_name(repository)
            .branch_name(branch()?)
            .parent_commit_id(NO_COMMIT)
            .delete_files(file);
        let expected = [
            "ParentCommitDoesNotExistException",
            "ParentCommitIdOutdatedException",
            "FileDoesNotExistException",
            "BranchDoesNotExistException",
        ];
        let create_commit = authorized(ctx, &expected, call.send()).await;

        let base = &self.target.connection.branch;
        let same = Target::builder().repository_name(repository).source_reference(base).destination_reference(base);
        let call = client.create_pull_request().title(PROBE_TEXT).targets(same.build()?);
        let create_pull = authorized(ctx, &["SourceAndDestinationAreSameException"], call.send()).await;
        Ok(all(&[create_branch, create_commit, create_pull]))
    }

    async fn can_fast_forward(&self, ctx: &Ctx) -> Option<bool> {
        let call = self
            .codecommit
            .merge_pull_request_by_fast_forward()
            .pull_request_id(NO_PULL)
            .repository_name(self.repository())
            .source_commit_id(NO_COMMIT);
        let expected = ["PullRequestDoesNotExistException", "TipOfSourceReferenceIsDifferentException"];
        authorized(ctx, &expected, call.send()).await
    }

    /// Whether the role may manage approval rules, read approvals and comment.
    async fn can_review(&self, ctx: &Ctx) -> Option<bool> {
        let client = &self.codecommit;
        let content = Approvers { required: 1.0, members: Vec::new() }.to_content();
        let create = client
            .create_pull_request_approval_rule()
            .pull_request_id(NO_PULL)
            .approval_rule_name(PROBE_RULE)
            .approval_rule_content(&content);
        let update = client
            .update_pull_request_approval_rule_content()
            .pull_request_id(NO_PULL)
            .approval_rule_name(PROBE_RULE)
            .new_rule_content(&content);
        let delete =
            client.delete_pull_request_approval_rule().pull_request_id(NO_PULL).approval_rule_name(PROBE_RULE);
        let approvals = client.get_pull_request_approval_states().pull_request_id(NO_PULL).revision_id(NO_COMMIT);
        // Two commits, for the provider refuses the same one twice before it looks for the pull request.
        let comment = client
            .post_comment_for_pull_request()
            .pull_request_id(NO_PULL)
            .repository_name(self.repository())
            .before_commit_id(NO_COMMIT)
            .after_commit_id(NO_OTHER_COMMIT)
            .content(PROBE_TEXT);
        all(&[
            authorized(ctx, NO_SUCH_PULL, create.send()).await,
            authorized(ctx, NO_SUCH_PULL, update.send()).await,
            authorized(ctx, NO_SUCH_PULL, delete.send()).await,
            authorized(ctx, NO_SUCH_PULL, approvals.send()).await,
            authorized(ctx, NO_SUCH_PULL, comment.send()).await,
        ])
    }
}
