//! The files of one commit.

use base::Result;
use connectors::source::{
    FILE_TOO_LARGE_REASON, LINK_REASON, SENSITIVE_REASON, SnapshotSize, check_path, fit_snapshot, is_digits,
    snapshot_file,
};
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFile, RuntimeSnapshotFileKind};
use domain::{Code, names_credentials};
use jsjson::decode_utf8;

use crate::session::Session;

/// The largest file a snapshot keeps the content of.
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;

/// One entry of a tree as `git ls-tree` states it: `<mode> <kind> <id>\t<path>`.
struct Entry<'a> {
    mode: &'a str,
    kind: &'a str,
    id: &'a str,
    path: &'a str,
}

impl<'a> Entry<'a> {
    fn read(line: &'a str) -> Option<Entry<'a>> {
        let (object, path) = line.split_once('\t')?;
        let mut fields = object.split(' ');
        let (mode, kind, id) = (fields.next()?, fields.next()?, fields.next()?);
        let object_id = !id.is_empty() && id.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        let stated =
            is_digits(mode) && !kind.is_empty() && object_id && !path.is_empty() && fields.next().is_none();
        stated.then_some(Entry { mode, kind, id, path })
    }

    /// What the entry is when it is no file of the repository.
    fn link(&self) -> Option<RuntimeSnapshotFileKind> {
        match (self.kind, self.mode) {
            ("commit", _) => Some(RuntimeSnapshotFileKind::Submodule),
            (_, "120000") => Some(RuntimeSnapshotFileKind::Symlink),
            _ => None,
        }
    }

    /// The entry without its content, which the object's id stands for.
    fn without_content(&self, kind: RuntimeSnapshotFileKind, reason: &str) -> RuntimeSnapshotFile {
        RuntimeSnapshotFile {
            path: self.path.into(),
            digest: self.id.into(),
            reason: Some(reason.into()),
            ..RuntimeSnapshotFile::new(EEncoding::Utf8, kind)
        }
    }
}

impl Session<'_> {
    /// The snapshot of a commit that was fetched, its files in the order of the tree.
    pub async fn snapshot(&self, sha: &str) -> Result<RuntimeSnapshot> {
        let listing = self.local(&["ls-tree", "-rz", "--full-tree", sha], b"").await?;
        let mut files = Vec::new();
        let mut size = SnapshotSize::default();
        for line in decode_utf8(&listing).split('\0').filter(|line| !line.is_empty()) {
            let entry = Entry::read(line).ok_or(Code::ProviderUnavailable)?;
            check_path(entry.path)?;
            let file = self.file(&entry).await?;
            // A commit whose text alone is past the limit is refused before the rest is read.
            size.add(&file)?;
            files.push(file);
        }
        fit_snapshot(&mut files)?;
        Ok(RuntimeSnapshot { sha: sha.into(), files, complete: true })
    }

    async fn file(&self, entry: &Entry<'_>) -> Result<RuntimeSnapshotFile> {
        let link = entry.link();
        if names_credentials(entry.path) {
            let kind = link.unwrap_or(RuntimeSnapshotFileKind::Text);
            return Ok(entry.without_content(kind, SENSITIVE_REASON));
        }
        if let Some(link) = link {
            return Ok(entry.without_content(link, LINK_REASON));
        }
        let size = self.text(&["cat-file", "-s", entry.id]).await?;
        if size.parse().is_ok_and(|size: usize| size > MAX_FILE_BYTES) {
            return Ok(entry.without_content(RuntimeSnapshotFileKind::Text, FILE_TOO_LARGE_REASON));
        }
        let content = self.local(&["cat-file", "blob", entry.id], b"").await?;
        Ok(snapshot_file(entry.path, &content, entry.mode == "100755"))
    }
}
