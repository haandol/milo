//! Who may do what: every check reads the caller's current state from the store.

use base::Result;
use cstore::{Membership, Project, ProjectStatus, Provider, Role, User, WorkRequest};
use ctx::Ctx;
use domain::{Code, Failure, ensure, fail};
use store::{Kind, atomic};

use crate::state_store::{required, stored};
use crate::{Context, hash_text};

/// The providers new connections and repository work use; GitLab history stays readable.
pub const ACTIVE_SOURCE_PROVIDERS: [Provider; 2] = [Provider::Github, Provider::Codecommit];

/// Refuses work on a project that is not active or whose provider takes no new work (`not_ready`).
pub fn ensure_active(project: &Project) -> Result<()> {
    let is_served = ACTIVE_SOURCE_PROVIDERS.contains(&project.connection.provider);
    ensure(project.status == ProjectStatus::Active && is_served, Code::NotReady)
}

/// The id of a user's membership record in a project.
pub fn membership_id(project_id: &str, user_id: &str) -> String {
    hash_text(format!("{project_id}:{user_id}"))
}

fn rank(role: Role) -> u8 {
    match role {
        Role::Viewer => 0,
        Role::Contributor => 1,
        Role::Admin => 2,
    }
}

impl Context {
    /// Checks a worker's lease authority at admission; an ordinary API context admits.
    pub async fn check_control(&self, ctx: &Ctx) -> Result<()> {
        match &self.control_guard {
            Some(guard) => guard(ctx.clone()).await,
            None => Ok(()),
        }
    }

    /// The enabled user with the id; a missing or disabled one is `unauthenticated`.
    pub async fn user(&self, ctx: &Ctx, id: &str) -> Result<User> {
        let user = stored::<User>(ctx, &*self.store, id).await?.filter(|user| user.enabled);
        Ok(user.ok_or(Code::Unauthenticated)?)
    }

    /// The enabled user a caller names, for example as a member or an assignee. A missing or disabled one is
    /// `not_found`: it says nothing about the caller's own sign-in.
    pub async fn named(&self, ctx: &Ctx, id: &str) -> Result<User> {
        let user = self.user(ctx, id).await;
        user.map_err(|error| match error.find::<Failure>() {
            Some(Failure { code: Code::Unauthenticated }) => Code::NotFound.error(),
            _ => error,
        })
    }

    async fn membership(&self, ctx: &Ctx, project_id: &str, user_id: &str) -> Result<Option<Membership>> {
        stored(ctx, &*self.store, &membership_id(project_id, user_id)).await
    }

    /// The current role of an enabled actor in a project; an actor without one is `forbidden`.
    pub async fn role(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Role> {
        self.user(ctx, actor_id).await?;
        let membership = self.membership(ctx, project_id, actor_id).await?;
        Ok(membership.ok_or(Code::Forbidden)?.role)
    }

    /// The project the actor holds at least the minimum role in, read after the admission check; a lower role is
    /// `forbidden`.
    pub async fn project(&self, ctx: &Ctx, actor_id: &str, id: &str, minimum: Role) -> Result<Project> {
        self.check_control(ctx).await?;
        let role = self.role(ctx, actor_id, id).await?;
        ensure(rank(role) >= rank(minimum), Code::Forbidden)?;
        required(ctx, &*self.store, id).await
    }

    /// The project whose business-model meaning the actor owns: as an administrator, or as a contributor the
    /// administrators designated a domain expert.
    pub async fn business_model_owner(&self, ctx: &Ctx, actor_id: &str, project_id: &str) -> Result<Project> {
        let project = self.project(ctx, actor_id, project_id, Role::Contributor).await?;
        let membership = self.membership(ctx, project_id, actor_id).await?;
        let owns = |member: Membership| member.role == Role::Admin || member.domain_expert == Some(true);
        ensure(membership.is_some_and(owns), Code::Forbidden)?;
        Ok(project)
    }

    /// An enabled human administrator of the project, under whose current authority background preparation such as a
    /// baseline candidate or a model re-evaluation runs; None when the project has none.
    ///
    /// The installation agent is never one: what Milo does on its own is never recorded as the agent's, and while the
    /// agent is the project's only administrator that work waits for a person.
    pub async fn administrator(&self, ctx: &Ctx, project_id: &str) -> Result<Option<User>> {
        for member in self.store.list(ctx, Kind::Memberships, Some(project_id)).await? {
            let member: Membership = cstore::decode(&member)?;
            if member.role != Role::Admin {
                continue;
            }
            let user = stored::<User>(ctx, &*self.store, &member.user_id).await?;
            let user = user.filter(|user| user.enabled && user.agent != Some(true));
            if user.is_some() {
                return Ok(user);
            }
        }
        Ok(None)
    }

    /// Whom Milo's own work for something a user set up, such as a tracker connection's polls and the requests its
    /// tickets become, acts as: that user, unless it is the installation agent, which never acts for Milo; then the
    /// project's human [`administrator`](Self::administrator). Without one the work is `forbidden` and waits for a
    /// person, as it does for an owner who lost the role.
    pub async fn on_behalf_of(&self, ctx: &Ctx, user_id: &str, project_id: &str) -> Result<User> {
        let user = self.user(ctx, user_id).await?;
        if user.agent != Some(true) {
            return Ok(user);
        }
        Ok(self.administrator(ctx, project_id).await?.ok_or(Code::Forbidden)?)
    }

    /// The project of a request whose work the actor has authority over: starting, resuming or cancelling its runs, and
    /// reviewing or revising its decisions. The actor needs current contributor access and must be a project
    /// administrator, the requester or the assigned contributor. Answering clarification questions is narrower: it
    /// excludes administrators who are neither the requester nor the assignee.
    pub async fn own_request(&self, ctx: &Ctx, actor_id: &str, request: &WorkRequest) -> Result<Project> {
        let project = self.project(ctx, actor_id, &request.project_id, Role::Contributor).await?;
        let role = self.role(ctx, actor_id, &project.id).await?;
        let owns = role == Role::Admin
            || request.initiator_id == actor_id
            || request.assignee_id.as_deref() == Some(actor_id);
        if !owns {
            return fail(Code::Forbidden);
        }
        Ok(project)
    }

    /// Runs the operation in one transaction after the admission check and the actor's current enablement, and records
    /// it in the project's audit log as the actor's action on the target. The operation is one of
    /// [`store::atomic`]: it uses the context it is given and may run again.
    pub async fn write<T, F, Fut>(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        action: &str,
        target_id: &str,
        operation: F,
    ) -> Result<T>
    where
        F: Fn(Ctx) -> Fut + Send + Sync,
        Fut: Future<Output = Result<T>> + Send,
        T: Send,
    {
        let operation = &operation;
        let done = |ctx| async move { Ok((operation(ctx).await?, true)) };
        Ok(self.write_once(ctx, actor_id, project_id, action, target_id, done).await?.0)
    }

    /// Does what [`Context::write`] does with an operation that may find its work done already: it answers its value and
    /// whether this call did anything, and a call that did nothing leaves no audit entry.
    pub async fn write_once<T, F, Fut>(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        action: &str,
        target_id: &str,
        operation: F,
    ) -> Result<(T, bool)>
    where
        F: Fn(Ctx) -> Fut + Send + Sync,
        Fut: Future<Output = Result<(T, bool)>> + Send,
        T: Send,
    {
        let operation = &operation;
        let transaction = atomic(&*self.store, ctx, |ctx| async move {
            self.check_control(&ctx).await?;
            self.user(&ctx, actor_id).await?;
            let (value, is_done) = operation(ctx.clone()).await?;
            if is_done {
                self.store.audit(&ctx, project_id, actor_id, action, target_id, self.now())?;
            }
            Ok((value, is_done))
        });
        transaction.await
    }
}
