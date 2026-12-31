//! A project's repository as its provider answers.

use base::Result;
use connectors::source::{Credential, Port, ProbeResult};
use cruntime::RuntimeSnapshot;
use cstore::{Project, RemotePull, SourceConnection};
use ctx::Ctx;
use domain::Code;
use platform::{Context, source_credential};

/// A project's repository, read with the project's own credential.
pub(crate) struct Repository<'a> {
    source: &'a dyn Port,
    connection: &'a SourceConnection,
    credential: Credential,
}

impl<'a> Repository<'a> {
    pub async fn open(ctx: &Ctx, context: &'a Context, project: &'a Project) -> Result<Repository<'a>> {
        let connection = &project.connection;
        let secret = context.store.secret(ctx, &project.id, &connection.credential_id).await?;
        let source = context.source.as_deref().ok_or(Code::NotReady)?;
        Ok(Repository { source, connection, credential: source_credential(secret) })
    }

    pub async fn probe(&self, ctx: &Ctx) -> Result<ProbeResult> {
        self.source.probe(ctx, self.connection.into(), &self.credential).await
    }

    pub async fn snapshot(&self, ctx: &Ctx, sha: &str) -> Result<RuntimeSnapshot> {
        self.source.snapshot(ctx, self.connection, &self.credential, sha).await
    }

    pub async fn pull(&self, ctx: &Ctx, remote_id: &str) -> Result<RemotePull> {
        self.source.pull(ctx, self.connection.into(), &self.credential, remote_id).await
    }

    /// Whether the version is the commit or has it in its history; None when the provider cannot say.
    pub async fn contains(&self, ctx: &Ctx, version: &str, commit: &str) -> Result<Option<bool>> {
        self.source.contains_commit(ctx, self.connection, &self.credential, version, commit).await
    }
}
