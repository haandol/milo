//! The files of one commit.

use std::collections::{HashSet, VecDeque};

use aws_sdk_codecommit::types::FileModeTypeEnum;
use base::Result;
use connectors::source::{
    FILE_TOO_LARGE_REASON, LINK_REASON, SENSITIVE_REASON, SnapshotSize, fit_snapshot, snapshot_file,
};
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use ctx::Ctx;
use domain::{Code, ensure, names_credentials};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use js::compare_utf16;

use crate::calls::read;
use crate::session::{MAX_FILE_BYTES, Session, relative_path};

/// How many blobs of a snapshot are read at a time.
const BLOB_READS: usize = 8;

/// A file whose content is still to be read.
struct Pending {
    path: String,
    blob_id: String,
    executable: bool,
}

/// What a commit lists: the entries that keep no content, and the files to read.
#[derive(Default)]
struct Listing {
    files: Vec<RuntimeSnapshotFile>,
    pending: Vec<Pending>,
}

/// An entry without its content, which the id of its object stands for.
fn without_content(path: String, id: String, kind: RuntimeSnapshotFileKind, reason: &str) -> RuntimeSnapshotFile {
    let reason = Some(reason.into());
    RuntimeSnapshotFile { path, digest: id, reason, ..RuntimeSnapshotFile::new(EEncoding::Utf8, kind) }
}

impl Listing {
    fn link(&mut self, path: Option<&str>, id: Option<String>, kind: RuntimeSnapshotFileKind) -> Result<()> {
        let path = relative_path(path)?;
        let id = object_id(id)?;
        let reason = if names_credentials(&path) { SENSITIVE_REASON } else { LINK_REASON };
        self.files.push(without_content(path, id, kind, reason));
        Ok(())
    }

    fn file(&mut self, path: Option<&str>, id: Option<String>, executable: bool) -> Result<()> {
        let path = relative_path(path)?;
        let blob_id = object_id(id)?;
        if names_credentials(&path) {
            self.files.push(without_content(path, blob_id, RuntimeSnapshotFileKind::Text, SENSITIVE_REASON));
        } else {
            self.pending.push(Pending { path, blob_id, executable });
        }
        Ok(())
    }
}

fn object_id(id: Option<String>) -> Result<String> {
    Ok(id.filter(|id| !id.is_empty()).ok_or(Code::ProviderUnavailable)?)
}

impl Session<'_> {
    /// Every file of the commit. Sensitive files, links and submodules carry no content, and a file over the per-file limit
    /// is listed without its content and with the reason. The snapshot is then fitted into its limit (see
    /// [`fit_snapshot`]), so which files keep their content depends only on the commit; one whose text alone does not fit
    /// is refused.
    pub async fn snapshot(&self, ctx: &Ctx, sha: &str) -> Result<RuntimeSnapshot> {
        let Listing { mut files, mut pending } = self.listing(ctx, sha).await?;
        pending.sort_by(|a, b| compare_utf16(&a.path, &b.path));
        let mut size = SnapshotSize::default();
        for batch in pending.chunks(BLOB_READS) {
            for file in self.contents(ctx, batch).await? {
                // A commit whose text alone is past the limit is refused before the rest is read.
                size.add(&file)?;
                files.push(file);
            }
        }
        files.sort_by(|a, b| compare_utf16(&a.path, &b.path));
        fit_snapshot(&mut files)?;
        Ok(RuntimeSnapshot { sha: sha.into(), files, complete: true })
    }

    /// Lists the commit folder by folder. A folder that cannot be listed is never taken for an empty one.
    async fn listing(&self, ctx: &Ctx, sha: &str) -> Result<Listing> {
        let mut listing = Listing::default();
        let mut folders = VecDeque::from(["/".to_owned()]);
        let mut visited = HashSet::new();
        while let Some(path) = folders.pop_front() {
            let call = self
                .codecommit
                .get_folder()
                .repository_name(self.repository())
                .commit_specifier(sha)
                .folder_path(&path);
            ensure(visited.insert(path), Code::ProviderUnavailable)?;
            let folder = read(ctx, || call.clone().send()).await?;
            ensure(folder.commit_id == sha, Code::ProviderUnavailable)?;
            for folder in folder.sub_folders.unwrap_or_default() {
                folders.push_back(format!("/{}", relative_path(folder.absolute_path())?));
            }
            for link in folder.symbolic_links.unwrap_or_default() {
                listing.link(link.absolute_path.as_deref(), link.blob_id, RuntimeSnapshotFileKind::Symlink)?;
            }
            for module in folder.sub_modules.unwrap_or_default() {
                listing.link(
                    module.absolute_path.as_deref(),
                    module.commit_id,
                    RuntimeSnapshotFileKind::Submodule,
                )?;
            }
            for file in folder.files.unwrap_or_default() {
                let executable = file.file_mode == Some(FileModeTypeEnum::Executable);
                listing.file(file.absolute_path.as_deref(), file.blob_id, executable)?;
            }
        }
        Ok(listing)
    }

    /// Reads the files side by side and answers them in their order. Every read is awaited; the first one to fail is the
    /// answer.
    async fn contents(&self, ctx: &Ctx, batch: &[Pending]) -> Result<Vec<RuntimeSnapshotFile>> {
        let reads = batch.iter().enumerate().map(|(place, file)| async move {
            let content = self.blob(ctx, Some(&file.blob_id)).await?;
            Ok((place, content.into_inner()))
        });
        let mut reads: FuturesUnordered<_> = reads.collect();
        let mut contents = vec![Vec::new(); batch.len()];
        let mut failed = None;
        while let Some(done) = reads.next().await {
            match done {
                Ok((place, content)) => contents[place] = content,
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        if let Some(error) = failed {
            return Err(error);
        }
        let files = batch.iter().zip(contents).map(|(file, content)| {
            if content.len() > MAX_FILE_BYTES {
                let (path, id) = (file.path.clone(), file.blob_id.clone());
                without_content(path, id, RuntimeSnapshotFileKind::Text, FILE_TOO_LARGE_REASON)
            } else {
                snapshot_file(file.path.as_str(), &content, file.executable)
            }
        });
        Ok(files.collect())
    }
}
