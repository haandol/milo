//! What every write of tier processing on a provider's pull request shares: for whom and on what it is made, its receipt,
//! and what is checked right before it is sent.

use base::Result;
use connectors::source::{Credential, Port, Target, TierComment};
use cstore::{OperationKind, Project, Pull, RemotePull, Role, User};
use ctx::Ctx;
use domain::{Code, PullReviewState, ensure};
use jsjson::{Object, Value};
use platform::ensure_active;
use projects::{ExternalWrite, Receipt, perform};
use review_domain::milo_heads;

use crate::automation::Automation;

/// A pull request that tier processing works on for an actor, with its project, as both were read.
#[derive(Clone, Copy)]
pub(crate) struct Subject<'a> {
    pub actor: &'a User,
    pub project: &'a Project,
    pub pull: &'a Pull,
}

/// A pull request and its project with the access their provider gives Milo.
pub(crate) struct Connected<'a> {
    pub automation: &'a Automation,
    pub project: &'a Project,
    pub pull: &'a Pull,
    pub source: &'a dyn Port,
    pub credential: Credential,
}

/// What names a write on the pull request (see [`Receipt`]).
#[derive(Clone, Copy)]
pub(crate) struct Named<'a> {
    pub actor: &'a User,
    pub kind: OperationKind,
    pub key: &'a str,
    pub fingerprint: &'a str,
    pub tier_write: Option<&'a Object>,
}

impl Automation {
    pub(crate) async fn connect<'a>(
        &'a self,
        ctx: &Ctx,
        project: &'a Project,
        pull: &'a Pull,
    ) -> Result<Connected<'a>> {
        let credential = self.credential(ctx, project).await?;
        Ok(Connected { automation: self, project, pull, source: self.source()?, credential })
    }
}

impl Connected<'_> {
    /// The pull request as the provider shows it now.
    pub(crate) async fn remote(&self, ctx: &Ctx) -> Result<RemotePull> {
        let target = Target::from(&self.project.connection);
        self.source.pull(ctx, target, &self.credential, &self.pull.remote.remote_id).await
    }

    pub(crate) async fn review_state(&self, ctx: &Ctx) -> Result<PullReviewState> {
        let connection = &self.project.connection;
        let heads = milo_heads(self.pull);
        self.source.review_state(ctx, connection, &self.credential, &self.pull.remote, heads).await
    }

    pub(crate) async fn tier_comment(&self, ctx: &Ctx) -> Result<Option<TierComment>> {
        let connection = &self.project.connection;
        self.source.tier_comment(ctx, connection, &self.credential, &self.pull.remote).await
    }

    /// The project as it is now, while it is active and the actor may write to its provider.
    pub(crate) async fn writable_project(&self, ctx: &Ctx, actor: &User) -> Result<Project> {
        let context = &*self.automation.context;
        let project = context.project(ctx, &actor.id, &self.project.id, Role::Contributor).await?;
        ensure_active(&project)?;
        Ok(project)
    }

    /// Refuses a write that rests on the pull request's judgment once that judgment no longer stands.
    pub(crate) async fn ensure_judgment_stands(&self, ctx: &Ctx) -> Result<()> {
        let stored = self.automation.pull(ctx, &self.pull.id).await?;
        ensure(self.automation.is_current(ctx, &stored).await?, Code::Conflict)
    }

    /// Performs the write under its receipt (see [`perform`]).
    pub(crate) async fn perform<W: ExternalWrite>(
        &self,
        ctx: &Ctx,
        named: Named<'_>,
        write: &W,
    ) -> Result<W::Outcome> {
        let receipt = Receipt {
            actor_id: &named.actor.id,
            project_id: &self.project.id,
            kind: named.kind,
            key: named.key,
            target_id: &self.pull.id,
            fingerprint: named.fingerprint,
            intent: None,
            tier_write: named.tier_write,
            read_only: false,
        };
        perform(ctx, &self.automation.context, &receipt, write).await
    }
}

/// A pull request read from the provider, as records and receipts keep it.
pub(crate) fn remote_value(remote: &RemotePull) -> Value {
    jsjson::to_value(remote).expect("a pull request has a JSON form")
}
