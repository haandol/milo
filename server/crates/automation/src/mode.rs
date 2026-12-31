//! An administrator's choices of how the project's tiers are processed and its approvals counted.

use base::Result;
use cstore::{Profile, Project, ProjectReviewMode, Role, User};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, obj};
use records::{Entry, put, required};

use crate::automation::Automation;

impl Automation {
    /// The administrator's choice of how tiers are processed.
    ///
    /// Apply needs confirmed CI reads, reviewer requests with approval reads, conditional merge, at least one required
    /// external CI and, on CodeCommit, an active project reviewer; otherwise it is refused (`not_ready`) and the project
    /// stays as it was. What the new mode no longer allows is withdrawn right after; a withdrawal that fails or stays unclear
    /// is finished by the control loop, and the changed mode stands.
    pub async fn set_review_mode(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        mode: ProjectReviewMode,
        revision: f64,
    ) -> Result<Entry<Project>> {
        let context = &*self.context;
        let project = context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        if mode == ProjectReviewMode::Apply {
            let probe = context.current_source(ctx, &actor.id, project_id).await?;
            let profile = required::<Profile>(ctx, &*context.store, &project.profile_id).await?.value;
            let halted = self.apply_halted(ctx, &project, &probe.capabilities, false).await?;
            ensure(halted.is_none() && !profile.required_ci.is_empty(), Code::NotReady)?;
        }
        let action = "project.review_mode";
        let changed = self
            .change_project(ctx, actor, project_id, action, revision, |now| {
                obj! { "reviewMode" => mode.as_str(), "updatedAt" => now }
            })
            .await?;
        // The changed mode stands; every remote pass withdraws again.
        let _ = self.withdraw_all_disallowed(ctx, actor, project_id).await;
        Ok(changed)
    }

    /// The administrator's choice of solo operation for the project at its revision, recorded with that administrator and
    /// the time and in the project's audit log.
    ///
    /// It changes no remote state: each later approval count reads it, and counts the requester's own approval only while it
    /// applies (see [`rules::approval::count`]).
    pub async fn set_solo_operation(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        is_enabled: bool,
        revision: f64,
    ) -> Result<Entry<Project>> {
        self.context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        let action = "project.solo_operation";
        let change = |now: i64| {
            let choice = obj! { "enabled" => is_enabled, "changedBy" => &actor.id, "changedAt" => now };
            obj! { "soloOperation" => choice, "updatedAt" => now }
        };
        self.change_project(ctx, actor, project_id, action, revision, change).await
    }

    /// Changes the project at the revision under the administrator's current authority.
    async fn change_project(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        action: &str,
        revision: f64,
        changes: impl Fn(i64) -> Object + Send + Sync,
    ) -> Result<Entry<Project>> {
        let context = &*self.context;
        let store = &*context.store;
        let changes = &changes;
        let change = context.write(ctx, &actor.id, project_id, action, project_id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let current = required::<Project>(&ctx, store, project_id).await?;
            ensure(current.value.revision == revision, Code::Conflict)?;
            let mut next = current.object().clone();
            next.extend(changes(context.now()).iter());
            put::<Project>(&ctx, store, next, current.value.revision).await
        });
        change.await
    }
}
