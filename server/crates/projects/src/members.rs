//! The members of a project and the provider identities they review under.

use base::Result;
use connectors::source::ReviewerCheck;
use cstore::{Membership, Project, ProjectReviewer, ProjectReviewerStatus, ProjectStatus, Role, User};
use ctx::Ctx;
use domain::{Code, ensure};
use js::to_lower_case;
use jsjson::{JsStr, obj};
use platform::{ACTIVE_SOURCE_PROVIDERS, ensure_no_project_secret, hash_text, membership_id, source_credential};
use records::{Entry, listed, put, stored, unique};
use rules::approval::reviewer_person;
use store::Kind;

use crate::projects::Projects;

/// The id of the one reviewer record a member has in a project, so a member links at most one provider identity.
pub fn reviewer_id(project_id: &str, user_id: &str) -> String {
    hash_text(format!("{project_id}:reviewer:{user_id}"))
}

/// The provider identity to link to a member, None to remove the link, and the commit emails the member's commits carry.
/// Either may hold a secret until it is checked, so it cannot be printed.
#[derive(Clone, Default)]
pub struct ReviewerInput {
    pub identity: Option<String>,
    pub commit_emails: Vec<String>,
}

/// A user in a project.
#[derive(Clone, Copy)]
struct Member<'a> {
    project_id: &'a str,
    user_id: &'a str,
}

impl Member<'_> {
    fn membership_id(self) -> String {
        membership_id(self.project_id, self.user_id)
    }

    fn reviewer_id(self) -> String {
        reviewer_id(self.project_id, self.user_id)
    }
}

impl Projects {
    /// An administrator's change of a user's membership: without a role it is removed, never the administrator's own, and
    /// otherwise it is set to the role. A designation as domain expert left out keeps the current one; a viewer is never
    /// one. A removed member's provider identity no longer counts as a reviewer. Any change moves the project's authority
    /// epoch.
    pub async fn member(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        user_id: &str,
        role: Option<Role>,
        domain_expert: Option<bool>,
    ) -> Result<()> {
        let member = Member { project_id: id, user_id };
        let write = self.context.write(ctx, actor_id, id, "membership.changed", user_id, |ctx| async move {
            let project = self.administered(&ctx, actor_id, id).await?;
            self.context.named(&ctx, user_id).await?;
            match role {
                Some(role) => self.set_membership(&ctx, member, role, domain_expert).await?,
                None => {
                    ensure(user_id != actor_id, Code::InvalidInput)?;
                    self.remove_membership(&ctx, member).await?;
                }
            }
            self.move_epoch(&ctx, &project).await
        });
        write.await
    }

    async fn set_membership(
        &self,
        ctx: &Ctx,
        member: Member<'_>,
        role: Role,
        domain_expert: Option<bool>,
    ) -> Result<()> {
        let store = &*self.context.store;
        let id = member.membership_id();
        let current = stored::<Membership>(ctx, store, &id).await?;
        let designated = current.as_ref().and_then(|current| current.value.domain_expert);
        // Viewers cannot confirm business meaning.
        let is_expert = role != Role::Viewer && domain_expert.or(designated).unwrap_or(false);
        let expected = current.as_ref().map_or(0.0, |current| current.value.revision);
        let record = match current {
            Some(current) => current.object().clone(),
            None => self.context.entity(member.project_id, id).object(),
        };
        let record =
            record.with("userId", member.user_id).with("role", role.as_str()).with("domainExpert", is_expert);
        put::<Membership>(ctx, store, record, expected).await?;
        Ok(())
    }

    async fn remove_membership(&self, ctx: &Ctx, member: Member<'_>) -> Result<()> {
        let store = &*self.context.store;
        store.remove_membership(ctx, &member.membership_id()).await?;
        // A former member's provider identity can no longer count as a reviewer.
        if let Some(reviewer) = active_reviewer(stored(ctx, store, &member.reviewer_id()).await?) {
            self.retire_reviewer(ctx, &reviewer).await?;
        }
        Ok(())
    }

    async fn retire_reviewer(
        &self,
        ctx: &Ctx,
        reviewer: &Entry<ProjectReviewer>,
    ) -> Result<Entry<ProjectReviewer>> {
        let retired = reviewer.object().clone().with("status", ProjectReviewerStatus::Removed.as_str());
        let retired = retired.with("updatedAt", self.context.now());
        put(ctx, &*self.context.store, retired, reviewer.value.revision).await
    }

    async fn move_epoch(&self, ctx: &Ctx, project: &Entry<Project>) -> Result<()> {
        let moved = self.with_epoch_moved(project.object().clone(), &project.value);
        put::<Project>(ctx, &*self.context.store, moved, project.value.revision).await?;
        Ok(())
    }

    /// Links one provider identity to one project member of any role, or removes the link. Only an administrator may do
    /// either, and either moves the project's authority epoch.
    ///
    /// A registration needs a connected project and an existing member who is a person, not the installation agent, before
    /// the provider is asked. The provider must then answer that the identity is one person who can reach the repository: a
    /// shared identity is `invalid_input`, one without access `provider_denied`, and an answer it leaves open `not_ready`.
    /// The person each identity names and the commit emails stay unique across active reviewers: identities compare
    /// without case, and IAM Identity Center sessions of one account by session name whatever their permission set, so a
    /// member who registers again under another permission set stays the same reviewer while another member cannot claim that
    /// person. A registration whose identity, name or commit emails hold one of the project's secrets is refused with
    /// `invalid_input`, before the provider is asked when a person wrote it. A removal never contacts the provider.
    pub async fn reviewer(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        user_id: &str,
        input: &ReviewerInput,
    ) -> Result<Entry<ProjectReviewer>> {
        let member = Member { project_id: id, user_id };
        let observed = &self.context.project(ctx, actor_id, id, Role::Admin).await?;
        let check = match &input.identity {
            Some(identity) => {
                Some(self.verified_reviewer(ctx, observed, member, identity, &input.commit_emails).await?)
            }
            None => None,
        };
        let check = check.as_ref();
        let emails = input.commit_emails.iter().map(|email| {
            let email: &JsStr = email.as_ref();
            to_lower_case(&email.trim().well_formed())
        });
        let emails = &unique(emails);
        let action = if check.is_some() { "reviewer.registered" } else { "reviewer.removed" };
        let write = self.context.write(ctx, actor_id, id, action, user_id, |ctx| async move {
            let project = self.administered(&ctx, actor_id, id).await?;
            let (connection, before) = (&project.value.connection, &observed.connection);
            let is_same_connection = connection.repository_id == before.repository_id
                && connection.credential_id == before.credential_id;
            ensure(is_same_connection, Code::Conflict)?;
            let current = stored(&ctx, &*self.context.store, &member.reviewer_id()).await?;
            let reviewer = match check {
                Some(check) => self.register_reviewer(&ctx, &project.value, member, current, check, emails).await?,
                None => {
                    let current = active_reviewer(current).ok_or(Code::NotFound)?;
                    self.retire_reviewer(&ctx, &current).await?
                }
            };
            self.move_epoch(&ctx, &project).await?;
            Ok(reviewer)
        });
        write.await
    }

    async fn is_member(&self, ctx: &Ctx, member: Member<'_>) -> Result<bool> {
        let membership = self.context.store.get(ctx, Kind::Memberships, &member.membership_id()).await?;
        Ok(membership.is_some())
    }

    /// What the provider says of a would-be reviewer: one person who can reach the repository. A disconnected or retired
    /// connection, a user who is no member, the installation agent and a text that holds a secret are refused without
    /// asking it.
    async fn verified_reviewer(
        &self,
        ctx: &Ctx,
        project: &Project,
        member: Member<'_>,
        identity: &str,
        commit_emails: &[String],
    ) -> Result<ReviewerCheck> {
        let (store, connection) = (&*self.context.store, &project.connection);
        let is_connected =
            project.status != ProjectStatus::Disconnected && ACTIVE_SOURCE_PROVIDERS.contains(&connection.provider);
        ensure(is_connected, Code::NotReady)?;
        ensure(self.is_member(ctx, member).await?, Code::NotFound)?;
        let user = stored::<User>(ctx, store, member.user_id).await?;
        ensure(user.is_none_or(|user| user.value.agent != Some(true)), Code::InvalidInput)?;
        let texts = obj! { "identity" => identity, "commitEmails" => commit_emails };
        ensure_no_project_secret(ctx, store, member.project_id, &texts.into()).await?;
        let credential = store.secret(ctx, member.project_id, &connection.credential_id).await?;
        let source = self.context.source.as_deref().ok_or(Code::NotReady)?;
        let check = source.verify_reviewer(ctx, connection, &source_credential(credential), identity).await?;
        // A definite shared identity is invalid input and a definite lack of access a denial; what the provider left
        // unanswered stays unverified.
        ensure(check.person != Some(false), Code::InvalidInput)?;
        ensure(check.access != Some(false), Code::ProviderDenied)?;
        ensure(check.person.is_some() && check.access.is_some(), Code::NotReady)?;
        Ok(check)
    }

    async fn register_reviewer(
        &self,
        ctx: &Ctx,
        project: &Project,
        member: Member<'_>,
        current: Option<Entry<ProjectReviewer>>,
        check: &ReviewerCheck,
        emails: &[String],
    ) -> Result<Entry<ProjectReviewer>> {
        let store = &*self.context.store;
        ensure(project.status != ProjectStatus::Disconnected, Code::NotReady)?;
        ensure(self.is_member(ctx, member).await?, Code::NotFound)?;
        let person = reviewer_person(&check.identity);
        let is_same_person = |reviewer: &ProjectReviewer| reviewer_person(&reviewer.identity) == person;
        // Replacing a member's identity is an explicit removal followed by a new registration.
        let is_replacing = current.as_ref().is_some_and(|current| {
            current.value.status == ProjectReviewerStatus::Active && !is_same_person(&current.value)
        });
        ensure(!is_replacing, Code::Conflict)?;
        let reviewers = listed::<ProjectReviewer>(ctx, store, Some(member.project_id)).await?;
        let is_claimed = reviewers.iter().map(|other| &other.value).any(|other| {
            other.status == ProjectReviewerStatus::Active
                && other.user_id != member.user_id
                && (is_same_person(other) || other.commit_emails.iter().any(|email| emails.contains(email)))
        });
        ensure(!is_claimed, Code::Conflict)?;
        let expected = current.as_ref().map_or(0.0, |current| current.value.revision);
        let record = match current {
            Some(current) => current.object().clone(),
            None => self.context.entity(member.project_id, member.reviewer_id()).object(),
        };
        let registered = record
            .with("userId", member.user_id)
            .with("provider", project.connection.provider.as_str())
            .with("identity", &check.identity)
            .with("displayName", &check.display_name)
            .with("commitEmails", emails)
            .with("status", ProjectReviewerStatus::Active.as_str())
            .with("updatedAt", self.context.now());
        // Identities and commit emails are matched as written, so one holding a secret is refused.
        ensure_no_project_secret(ctx, store, member.project_id, &(&registered).into()).await?;
        put(ctx, store, registered, expected).await
    }
}

fn active_reviewer(reviewer: Option<Entry<ProjectReviewer>>) -> Option<Entry<ProjectReviewer>> {
    reviewer.filter(|reviewer| reviewer.value.status == ProjectReviewerStatus::Active)
}
