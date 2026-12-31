use base::Result;
use connectors::source::{Credential, Port};
use cruntime::RuntimeSnapshot;
use cstore::Project;
use ctx::Ctx;
use domain::Code;
use platform::{Context, source_credential};

/// A project's repository, read with the project's own credential.
pub(crate) struct Repository<'a> {
    pub source: &'a dyn Port,
    pub project: &'a Project,
    pub credential: Credential,
}

impl Repository<'_> {
    pub(crate) async fn open<'a>(ctx: &Ctx, context: &'a Context, project: &'a Project) -> Result<Repository<'a>> {
        let source = context.source.as_deref().ok_or(Code::NotReady)?;
        let credential = context.store.secret(ctx, &project.id, &project.connection.credential_id).await?;
        Ok(Repository { source, project, credential: source_credential(credential) })
    }

    pub(crate) async fn snapshot(&self, ctx: &Ctx, sha: &str) -> Result<RuntimeSnapshot> {
        self.source.snapshot(ctx, &self.project.connection, &self.credential, sha).await
    }

    /// The trees of the three commits. All of them are read, and the first that fails fails them.
    pub(crate) async fn snapshots(&self, ctx: &Ctx, shas: [&str; 3]) -> Result<[RuntimeSnapshot; 3]> {
        let [first, second, third] = shas;
        let first = self.snapshot(ctx, first).await;
        let second = self.snapshot(ctx, second).await;
        let third = self.snapshot(ctx, third).await;
        Ok([first?, second?, third?])
    }
}
