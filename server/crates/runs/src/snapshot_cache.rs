//! The source snapshots a process read, for the steps that follow a running round.

use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use connectors::source;
use cruntime::RuntimeSnapshot;
use cstore::{Project, SourceConnection};
use ctx::Ctx;
use domain::Code;

use crate::Runs;

/// How many source snapshots a process keeps. A snapshot takes at most the source adapters' 48 MiB as encoded, so they stay
/// well inside a step's memory.
const ENTRIES: usize = 4;

/// The source snapshots this process read for runs, most recent last. A snapshot is the content of one commit, which never
/// changes, so a later step of the same project, connection and commit can use it instead of reading the whole repository
/// again.
#[derive(Default)]
pub(crate) struct SnapshotCache {
    entries: Mutex<Vec<(SnapshotKey, Arc<RuntimeSnapshot>)>>,
}

/// The project, the connection a snapshot was read through and the commit.
#[derive(Clone, PartialEq)]
struct SnapshotKey {
    project_id: String,
    provider: cstore::Provider,
    origin: String,
    repository: String,
    repository_id: String,
    clone_url: String,
    credential_id: String,
    sha: String,
}

impl SnapshotKey {
    fn of(project: &Project, sha: &str) -> SnapshotKey {
        let SourceConnection { provider, origin, repository, repository_id, clone_url, credential_id, .. } =
            project.connection.clone();
        SnapshotKey {
            project_id: project.id.clone(),
            provider,
            origin,
            repository,
            repository_id,
            clone_url,
            credential_id,
            sha: sha.to_owned(),
        }
    }
}

impl SnapshotCache {
    fn get(&self, key: &SnapshotKey) -> Option<Arc<RuntimeSnapshot>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let place = entries.iter().position(|(held, _)| held == key)?;
        let entry = entries.remove(place);
        let snapshot = entry.1.clone();
        entries.push(entry);
        Some(snapshot)
    }

    fn put(&self, key: SnapshotKey, snapshot: Arc<RuntimeSnapshot>) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|(held, _)| *held != key);
        if entries.len() >= ENTRIES {
            entries.remove(0);
        }
        entries.push((key, snapshot));
    }
}

impl Runs {
    /// The source snapshot of the run's commit. A run starting a round reads it from the provider; a step that follows a round
    /// already running takes this process's earlier read of the same commit when it has one.
    pub(crate) async fn run_snapshot(
        &self,
        ctx: &Ctx,
        project: &Project,
        credential: &source::Credential,
        sha: &str,
        is_following: bool,
    ) -> Result<Arc<RuntimeSnapshot>> {
        let key = SnapshotKey::of(project, sha);
        if is_following && let Some(cached) = self.snapshots.get(&key) {
            return Ok(cached);
        }
        let source = self.context.source.as_ref().ok_or(Code::NotReady)?;
        let read = Arc::new(source.snapshot(ctx, &project.connection, credential, sha).await?);
        if read.complete && read.sha == sha {
            self.snapshots.put(key, read.clone());
        }
        Ok(read)
    }
}
