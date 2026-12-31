//! The project services, and what all of them do to a project's records.

use std::sync::Arc;

use base::Result;
use connectors::source::{ProbeResult, Target};
use cstore::{
    Baseline, BaselineInvalidatedBy, BaselineStatus, Feedback, FeedbackTargetType, Membership, Project,
    ProjectStatus, Role, Run, RunStatus, User,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Raw, Value};
use platform::{Context, source_credential};
use records::{Entry, listed, object, put, required, stored};
use requests::cancellation_requested;
use store::{Credential, Kind};

use crate::approvals::DecisionApprovals;
use crate::project_input::{AgentChange, ProjectChange};

/// The project services: connecting and reconnecting a repository, its members and reviewers, an administrator's profile
/// revisions and the selection of the active profile.
pub struct Projects {
    pub(crate) context: Arc<Context>,
    /// What the check of a profile's workflow reads approved decisions by.
    pub(crate) approvals: DecisionApprovals,
}

/// A contributor's feedback on a run, pull request, policy or request of a project. Its body may hold a secret until it is
/// stored, so it cannot be printed.
#[derive(Clone)]
pub struct FeedbackInput {
    /// `run`, `pull`, `policy` or `request`.
    pub target_type: String,
    pub target_id: String,
    pub body: String,
}

impl Projects {
    pub fn new(context: Arc<Context>) -> Projects {
        Projects { approvals: DecisionApprovals::new(context.clone()), context }
    }

    /// The projects the actor is a member of, as stored, in the order of their memberships.
    pub async fn list(&self, ctx: &Ctx, actor_id: &str) -> Result<Vec<Raw>> {
        self.context.user(ctx, actor_id).await?;
        let store = &*self.context.store;
        let mut projects = Vec::new();
        for membership in listed::<Membership>(ctx, store, None).await? {
            if membership.value.user_id == actor_id {
                projects.push(store.require(ctx, Kind::Projects, &membership.value.project_id).await?);
            }
        }
        Ok(projects)
    }

    /// An administrator's change of the project's status or ontology setting (`input` holds the project's revision, and
    /// optionally `status` and `ontologyEnabled`). Any change moves the project's authority epoch. A project that is no
    /// longer active asks its queued, running and externally waiting runs to stop in the same transaction.
    pub async fn change(&self, ctx: &Ctx, actor_id: &str, id: &str, input: &Value) -> Result<Entry<Project>> {
        let change = &ProjectChange::read(input)?;
        let write = self.context.write(ctx, actor_id, id, "project.changed", id, |ctx| async move {
            let project = self.administered(&ctx, actor_id, id).await?;
            ensure(project.value.revision == change.revision, Code::Conflict)?;
            let mut changed = project.object().clone();
            if let Some(status) = change.status {
                changed.set("status", status.as_str());
            }
            if let Some(is_enabled) = change.ontology_enabled {
                changed.set("ontologyEnabled", is_enabled);
            }
            let changed = self.with_epoch_moved(changed, &project.value);
            let changed: Entry<Project> = put(&ctx, &*self.context.store, changed, change.revision).await?;
            if changed.value.status != ProjectStatus::Active {
                let open = [RunStatus::Queued, RunStatus::Running, RunStatus::AwaitingExternal];
                self.cancel_runs(&ctx, id, &open).await?;
            }
            Ok(changed)
        });
        write.await
    }

    /// Records a contributor's feedback with the project's secrets redacted from its body. A target of another project is
    /// `not_found`.
    pub async fn feedback(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &FeedbackInput,
    ) -> Result<Entry<Feedback>> {
        let FeedbackInput { target_type, target_id, body } = input;
        let (context, store) = (&*self.context, &*self.context.store);
        let write = context.write(ctx, actor_id, project_id, "feedback.created", target_id, |ctx| async move {
            context.project(&ctx, actor_id, project_id, Role::Contributor).await?;
            let target_type = FeedbackTargetType::parse(target_type).ok_or(Code::InvalidInput)?;
            let kind = match target_type {
                FeedbackTargetType::Run => Kind::Runs,
                FeedbackTargetType::Pull => Kind::Pulls,
                FeedbackTargetType::Policy => Kind::Policies,
                FeedbackTargetType::Request => Kind::Requests,
            };
            let target = object(&store.require(&ctx, kind, target_id).await?)?;
            ensure(target.text("projectId") == project_id, Code::NotFound)?;
            let feedback = context
                .new_entity(project_id)?
                .object()
                .with("targetType", target_type.as_str())
                .with("targetId", target_id)
                .with("body", store.redact(&ctx, project_id, body).await?)
                .with("authorId", actor_id);
            put(&ctx, store, feedback, 0.0).await
        });
        write.await
    }

    /// An installation operator's stop of the installation agent, or its permission to act again (`input` holds `enabled`
    /// and the agent user's revision). A stopped agent is refused from its next request on, since every request reads its
    /// user again, and its queued work no longer runs under its authority. Only a person who is an installation operator
    /// may do this, and only for the agent's user; the agent itself never can.
    pub async fn agent_enabled(&self, ctx: &Ctx, operator: &User, id: &str, input: &Value) -> Result<Entry<User>> {
        ensure(operator.operator && operator.agent != Some(true), Code::Forbidden)?;
        let change = &AgentChange::read(input)?;
        let action = if change.is_enabled { "installation_agent.enabled" } else { "installation_agent.disabled" };
        let store = &*self.context.store;
        let write = self.context.write(ctx, &operator.id, "installation", action, id, |ctx| async move {
            let agent = stored::<User>(&ctx, store, id).await?;
            let agent = agent
                .filter(|agent| agent.value.project_id == "installation" && agent.value.agent == Some(true))
                .ok_or(Code::NotFound)?;
            ensure(agent.value.revision == change.revision, Code::Conflict)?;
            let changed = agent.object().clone();
            let changed = changed.with("enabled", change.is_enabled).with("updatedAt", self.context.now());
            put(&ctx, store, changed, agent.value.revision).await
        });
        write.await
    }

    /// The project, of which the actor must be an administrator, with its record.
    pub(crate) async fn administered(&self, ctx: &Ctx, actor_id: &str, id: &str) -> Result<Entry<Project>> {
        self.context.project(ctx, actor_id, id, Role::Admin).await?;
        required(ctx, &*self.context.store, id).await
    }

    /// The project's record with its authority epoch moved on, updated now.
    pub(crate) fn with_epoch_moved(&self, record: Object, project: &Project) -> Object {
        record.with("authorityEpoch", project.authority_epoch + 1.0).with("updatedAt", self.context.now())
    }

    /// Asks the project's runs in one of the statuses to stop.
    pub(crate) async fn cancel_runs(&self, ctx: &Ctx, project_id: &str, statuses: &[RunStatus]) -> Result<()> {
        let store = &*self.context.store;
        for run in listed::<Run>(ctx, store, Some(project_id)).await? {
            if statuses.contains(&run.value.status) {
                let stopping = cancellation_requested(&run, self.context.now());
                put::<Run>(ctx, store, stopping, run.value.revision).await?;
            }
        }
        Ok(())
    }

    /// Marks the project's adopted baseline, when it has one, stale: it was reviewed under what `invalidated_by` changed,
    /// and only an administrator adopts again.
    pub(crate) async fn retire_baseline(
        &self,
        ctx: &Ctx,
        project: &Project,
        invalidated_by: BaselineInvalidatedBy,
    ) -> Result<()> {
        let Some(id) = &project.baseline_id else { return Ok(()) };
        let store = &*self.context.store;
        let baseline = required::<Baseline>(ctx, store, id).await?;
        let stale = baseline
            .object()
            .clone()
            .with("status", BaselineStatus::Stale.as_str())
            .with("invalidatedBy", invalidated_by.as_str())
            .with("updatedAt", self.context.now());
        put::<Baseline>(ctx, store, stale, baseline.value.revision).await?;
        Ok(())
    }

    /// What the provider says of a connection with the credential.
    pub(crate) async fn probe(
        &self,
        ctx: &Ctx,
        target: Target<'_>,
        credential: &Credential,
    ) -> Result<ProbeResult> {
        let source = self.context.source.as_deref().ok_or(Code::NotReady)?;
        source.probe(ctx, target, &source_credential(credential.clone())).await
    }
}
