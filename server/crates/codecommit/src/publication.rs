//! How a candidate reaches a repository: one conditional commit on Milo's branch, and its pull request.

use aws_sdk_codecommit::primitives::Blob;
use aws_sdk_codecommit::types::{
    ConflictResolutionStrategyTypeEnum, DeleteFileEntry, Difference, FileModeTypeEnum, MergeOptionTypeEnum,
    PutFileEntry, SetFileModeEntry, Target,
};
use base::Result;
use connectors::source::{Authority, CommitLimitExceeded, PublishInput, check_path, is_digits};
use connectors::values::content_bytes;
use cstore::{FileChange, RemotePull, RemotePullState};
use ctx::Ctx;
use domain::{Code, ensure};
use indexmap::{IndexMap, IndexSet};
use js::prefix_utf16;
use rules::source_providers::{CODE_COMMIT_COMMIT_FILE_BYTES, CODE_COMMIT_COMMIT_FILES};
use sha2::{Digest, Sha256};

use crate::calls::{authorized, read, write};
use crate::probe::NO_COMMIT;
use crate::pulls::DRAFT_PREFIX;
use crate::session::{FileVersion, Session, commit_id, is_commit_id, relative_path};

/// The longest title and description CodeCommit takes, in UTF-16 code units.
const MAX_TITLE: usize = 150;
const MAX_DESCRIPTION: usize = 10_240;

/// The author of Milo's commits.
const AUTHOR: &str = "Milo";
const EMAIL: &str = "milo@localhost";

/// The files of the published tree that may differ from the branch's; None is a file it does not have.
type Desired = IndexMap<String, Option<FileVersion>>;

/// What one commit changes.
#[derive(Default)]
struct Edits {
    put: Vec<PutFileEntry>,
    delete: Vec<DeleteFileEntry>,
    modes: Vec<SetFileModeEntry>,
}

impl Edits {
    fn len(&self) -> usize {
        self.put.len() + self.delete.len() + self.modes.len()
    }

    fn are_past_limits(&self) -> bool {
        self.len() > CODE_COMMIT_COMMIT_FILES
            || self.put.iter().any(|file| file.file_content().is_some_and(is_too_large))
    }
}

/// Whether CodeCommit takes no commit that writes the content.
fn is_too_large(content: &Blob) -> bool {
    content.as_ref().len() > CODE_COMMIT_COMMIT_FILE_BYTES
}

/// The entries as a call takes them: it leaves an empty list out.
fn unless_empty<T>(entries: Vec<T>) -> Option<Vec<T>> {
    (!entries.is_empty()).then_some(entries)
}

/// The paths a difference names: before and after the change.
fn paths(difference: &Difference) -> impl Iterator<Item = Result<String>> {
    let blobs = [difference.before_blob(), difference.after_blob()];
    let paths = blobs.into_iter().flatten().filter_map(|blob| blob.path()).filter(|path| !path.is_empty());
    paths.map(|path| relative_path(Some(path)))
}

/// The start of a text that CodeCommit takes. A character the cut splits is replaced, and what is sent is what is compared
/// with the stored text later.
fn cut(text: &str, length: usize) -> String {
    prefix_utf16(text, length).well_formed().into_owned()
}

impl Session<'_> {
    /// Writes the candidate as one conditional commit on the Milo branch and opens or updates its pull request.
    ///
    /// An update goes only to the pull request Milo recorded, while that is open at the expected head; a first pull request
    /// goes only onto a branch that shows none. A branch whose history lacks the tested base is first merged with it. A
    /// commit past CodeCommit's limits is refused before anything is written. Once something was written, a pull request
    /// that cannot be read back is `outcome_unknown`.
    pub async fn publish(&self, ctx: &Ctx, input: &PublishInput, authority: &dyn Authority) -> Result<RemotePull> {
        let probe = self.probe(ctx).await?;
        let permitted = probe.repository_id == self.target.connection.repository_id
            && probe.capabilities.publish != Some(false);
        ensure(permitted, Code::ProviderDenied)?;
        ensure(probe.branch_sha == input.base_sha, Code::Conflict)?;

        let existing = self.existing_pull(ctx, input).await?;
        let branch_head = self.expected_branch_head(ctx, input, existing.is_some()).await?;
        let mut parent = branch_head.clone().unwrap_or_else(|| input.base_sha.clone());
        // The pull request then compares with the current base, and shows only the candidate's changes instead of other
        // merged work.
        let behind = parent != input.base_sha && !self.contains(ctx, &parent, &input.base_sha).await?;
        if behind {
            self.check_base_merge(ctx, input, &parent).await?;
        }
        let mut desired = self.candidate(ctx, input).await?;
        if behind {
            let mut large = desired.clone();
            large.retain(|_, file| file.as_ref().is_some_and(|file| is_too_large(&file.content)));
            // One the branch has already is not written again.
            if self.edits(ctx, &parent, large).await?.are_past_limits() {
                return Err(CommitLimitExceeded.into());
            }
            parent = self.merge_base_into_branch(ctx, input, &parent, authority).await?;
        }
        if parent != input.base_sha {
            self.restore_base(ctx, &input.base_sha, &parent, &mut desired).await?;
        }
        let edits = self.edits(ctx, &parent, desired).await?;
        // The commit is refused before the branch or the commit is written, so the refusal is certain and holds no later
        // write back.
        if edits.are_past_limits() {
            return Err(CommitLimitExceeded.into());
        }
        let mut is_written = behind || edits.len() > 0;
        let head = if edits.len() == 0 {
            ensure(parent != input.base_sha, Code::NotReady)?;
            parent
        } else {
            if branch_head.is_none() {
                self.create_branch(ctx, input, authority).await?;
            }
            self.commit_edits(ctx, input, &parent, edits, authority).await?
        };

        let id = match existing {
            Some(pull) => {
                is_written |= self.update_texts(ctx, input, &pull.remote_id, authority).await?;
                pull.remote_id
            }
            None => {
                is_written = true;
                self.open_pull(ctx, input, &head, authority).await?
            }
        };
        let read = self.read_pull(ctx, &id).await;
        let published = read.map_err(|error| if is_written { Code::OutcomeUnknown.error() } else { error })?;
        ensure(published.head_sha == head && published.draft == input.draft, Code::OutcomeUnknown)?;
        Ok(published)
    }

    /// The pull request to update: the recorded one, or else the one the branch shows. It must be open on the branch at the
    /// expected head.
    async fn existing_pull(&self, ctx: &Ctx, input: &PublishInput) -> Result<Option<RemotePull>> {
        let id = match &input.expected_pull {
            Some(id) => Some(id.clone()),
            None => self.newest_pull(ctx, &input.branch).await?,
        };
        let existing = match id {
            Some(id) => Some(self.read_pull(ctx, &id).await?),
            None => None,
        };
        if let Some(pull) = &existing {
            ensure(pull.state == RemotePullState::Open && pull.branch == input.branch, Code::Conflict)?;
        }
        let head = existing.as_ref().map(|pull| &pull.head_sha);
        ensure(head == input.expected_head.as_ref(), Code::Conflict)?;
        Ok(existing)
    }

    /// The commit the branch points to, None without a branch. It must be the expected head, or the base when an
    /// interrupted first publication left the branch there: that carries nothing of the candidate.
    async fn expected_branch_head(&self, ctx: &Ctx, input: &PublishInput, pull: bool) -> Result<Option<String>> {
        let head = self.branch_head(ctx, &input.branch).await?;
        let reusable = !pull && input.expected_head.is_none() && head.as_ref() == Some(&input.base_sha);
        ensure(head == input.expected_head || reusable, Code::Conflict)?;
        Ok(head)
    }

    /// Refuses the merge of the base into the branch while nothing is written yet: when the role may not make it, or when
    /// the commit after it could be past CodeCommit's limits. That commit changes at most the candidate's paths and those
    /// the branch changed since it forked from the base.
    async fn check_base_merge(&self, ctx: &Ctx, input: &PublishInput, branch_head: &str) -> Result<()> {
        let call = self
            .codecommit
            .create_unreferenced_merge_commit()
            .repository_name(self.repository())
            .source_commit_specifier(NO_COMMIT)
            .destination_commit_specifier(NO_COMMIT)
            .merge_option(MergeOptionTypeEnum::ThreeWayMerge);
        let merge = authorized(ctx, &["CommitDoesNotExistException"], call.send()).await;
        // The target branch is the reference the role's permission is judged on, as in the merge itself.
        let call = self
            .codecommit
            .merge_branches_by_fast_forward()
            .repository_name(self.repository())
            .source_commit_specifier(NO_COMMIT)
            .destination_commit_specifier(&input.branch)
            .target_branch(&input.branch);
        let fast_forward = authorized(ctx, &["CommitDoesNotExistException"], call.send()).await;
        // An unclear answer is left to the write.
        ensure(merge != Some(false) && fast_forward != Some(false), Code::ProviderDenied)?;

        let call = self.merge_conflicts(&input.base_sha, branch_head, MergeOptionTypeEnum::ThreeWayMerge);
        let merged = read(ctx, || call.clone().send()).await?;
        let fork = commit_id(merged.base_commit_id())?;
        let mut touched: IndexSet<String> = input.changes.iter().map(|change| change.path.clone()).collect();
        for difference in self.differences(ctx, fork, branch_head).await? {
            for path in paths(&difference) {
                touched.insert(path?);
            }
        }
        if touched.len() > CODE_COMMIT_COMMIT_FILES {
            return Err(CommitLimitExceeded.into());
        }
        Ok(())
    }

    /// The files the candidate changes, as it wants them. Its changes describe the tested base's tree and are no patch on
    /// top of an earlier pull request.
    async fn candidate(&self, ctx: &Ctx, input: &PublishInput) -> Result<Desired> {
        let mut desired = Desired::new();
        for change in &input.changes {
            check_path(&change.path)?;
            ensure(!change.path.starts_with(".git/"), Code::InvalidInput)?;
            let file = match content_bytes(change) {
                Some(content) => {
                    let mode = self.mode_of(ctx, input, change).await?;
                    Some(FileVersion { content: Blob::new(content), mode })
                }
                None => None,
            };
            desired.insert(change.path.clone(), file);
        }
        Ok(desired)
    }

    /// The mode of a changed file: the one the change states, or else the one the file has in the base.
    async fn mode_of(&self, ctx: &Ctx, input: &PublishInput, change: &FileChange) -> Result<FileModeTypeEnum> {
        let prior = self.file_version(ctx, &input.base_sha, &change.path).await?;
        let was_executable = prior.is_some_and(|prior| prior.mode == FileModeTypeEnum::Executable);
        let executable = change.executable.unwrap_or(was_executable);
        Ok(if executable { FileModeTypeEnum::Executable } else { FileModeTypeEnum::Normal })
    }

    /// Merges the base into the branch, whose head is `parent`, and answers the merge commit.
    async fn merge_base_into_branch(
        &self,
        ctx: &Ctx,
        input: &PublishInput,
        parent: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        // Paths in conflict take the base's version; the commit after this one writes the complete candidate.
        let call = self
            .codecommit
            .create_unreferenced_merge_commit()
            .repository_name(self.repository())
            .source_commit_specifier(&input.base_sha)
            .destination_commit_specifier(parent)
            .merge_option(MergeOptionTypeEnum::ThreeWayMerge)
            .conflict_resolution_strategy(ConflictResolutionStrategyTypeEnum::AcceptSource)
            .author_name(AUTHOR)
            .email(EMAIL)
            .commit_message(format!("Milo task {}: include the tested base", input.task_id));
        let merge = write(ctx, authority, call.send()).await?.commit_id;
        let merge = merge.filter(|id| is_commit_id(id)).ok_or(Code::OutcomeUnknown)?;
        // A fast-forward moves the branch only while its tip is in the merge commit's history, so a person's commit made
        // meanwhile refuses it instead of being overwritten.
        let call = self
            .codecommit
            .merge_branches_by_fast_forward()
            .repository_name(self.repository())
            .source_commit_specifier(&merge)
            .destination_commit_specifier(&input.branch)
            .target_branch(&input.branch);
        write(ctx, authority, call.send()).await?;
        Ok(merge)
    }

    /// Wants every file in which the branch differs from the base as the base has it, unless the candidate changes it.
    async fn restore_base(&self, ctx: &Ctx, base: &str, parent: &str, desired: &mut Desired) -> Result<()> {
        for difference in self.differences(ctx, base, parent).await? {
            for path in paths(&difference) {
                let path = path?;
                if !desired.contains_key(&path) {
                    let file = self.file_version(ctx, base, &path).await?;
                    desired.insert(path, file);
                }
            }
        }
        Ok(())
    }

    /// What turns the tree of `parent` into the desired one.
    async fn edits(&self, ctx: &Ctx, parent: &str, desired: Desired) -> Result<Edits> {
        let mut edits = Edits::default();
        for (path, wanted) in desired {
            let present = self.file_version(ctx, parent, &path).await?;
            match (wanted, present) {
                (None, None) => {}
                (None, Some(_)) => edits.delete.push(DeleteFileEntry::builder().file_path(path).build()?),
                (Some(wanted), Some(present)) if present.content == wanted.content => {
                    if present.mode != wanted.mode {
                        let entry = SetFileModeEntry::builder().file_path(path).file_mode(wanted.mode);
                        edits.modes.push(entry.build()?);
                    }
                }
                (Some(wanted), _) => {
                    let entry = PutFileEntry::builder().file_path(path).file_content(wanted.content);
                    edits.put.push(entry.file_mode(wanted.mode).build()?);
                }
            }
        }
        Ok(edits)
    }

    async fn create_branch(&self, ctx: &Ctx, input: &PublishInput, authority: &dyn Authority) -> Result<()> {
        let call = self
            .codecommit
            .create_branch()
            .repository_name(self.repository())
            .branch_name(&input.branch)
            .commit_id(&input.base_sha);
        write(ctx, authority, call.send()).await?;
        Ok(())
    }

    /// Commits the edits on top of `parent`, which must still be the branch's head, and answers the commit.
    async fn commit_edits(
        &self,
        ctx: &Ctx,
        input: &PublishInput,
        parent: &str,
        edits: Edits,
        authority: &dyn Authority,
    ) -> Result<String> {
        let call = self
            .codecommit
            .create_commit()
            .repository_name(self.repository())
            .branch_name(&input.branch)
            .parent_commit_id(parent)
            .author_name(AUTHOR)
            .email(EMAIL)
            .commit_message(format!("Milo task {}", input.task_id))
            .set_put_files(unless_empty(edits.put))
            .set_delete_files(unless_empty(edits.delete))
            .set_set_file_modes(unless_empty(edits.modes));
        let commit = write(ctx, authority, call.send()).await?.commit_id;
        Ok(commit.filter(|id| is_commit_id(id)).ok_or(Code::OutcomeUnknown)?)
    }

    /// Writes the pull request's title and description where they differ from the wanted ones, and answers whether one did.
    async fn update_texts(
        &self,
        ctx: &Ctx,
        input: &PublishInput,
        id: &str,
        authority: &dyn Authority,
    ) -> Result<bool> {
        let current = self.pull_request(ctx, id).await?.ok_or(Code::Conflict)?;
        let (title, description) = texts(input);
        let has_title = current.title() == Some(&*title);
        let has_description = current.description().unwrap_or_default() == description;
        if !has_title {
            let call = self.codecommit.update_pull_request_title().pull_request_id(id).title(title);
            write(ctx, authority, call.send()).await?;
        }
        if !has_description {
            let call =
                self.codecommit.update_pull_request_description().pull_request_id(id).description(description);
            write(ctx, authority, call.send()).await?;
        }
        Ok(!has_title || !has_description)
    }

    /// Opens the pull request of a published head and answers its id.
    async fn open_pull(
        &self,
        ctx: &Ctx,
        input: &PublishInput,
        head: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        let (title, description) = texts(input);
        let target = Target::builder()
            .repository_name(self.repository())
            .source_reference(&input.branch)
            .destination_reference(&self.target.connection.branch);
        // CodeCommit takes a second creation for the same head of the task as the first one.
        let token = Sha256::digest(format!("{}:{}:{head}", input.task_id, input.branch));
        let call = self
            .codecommit
            .create_pull_request()
            .title(title)
            .description(description)
            .targets(target.build()?)
            .client_request_token(hex::encode(token));
        let created = write(ctx, authority, call.send()).await?;
        let id = created.pull_request.and_then(|pull| pull.pull_request_id);
        Ok(id.filter(|id| is_digits(id)).ok_or(Code::OutcomeUnknown)?)
    }
}

/// The title and the description of a publication's pull request.
fn texts(input: &PublishInput) -> (String, String) {
    let prefix = if input.draft { DRAFT_PREFIX } else { "" };
    (cut(&format!("{prefix}{}", input.title), MAX_TITLE), cut(&input.body, MAX_DESCRIPTION))
}
