//! The connection of a project to its repository. No credential is stored before the provider confirmed read access with
//! it, and each is sealed apart from the project's data.

use base::Result;
use connectors::source::{ProbeResult, Target};
use cstore::{
    BaselineInvalidatedBy, DevelopmentCheck, Profile, Project, ProjectStatus, Role, RunStatus, SourceConnection,
};
use ctx::Ctx;
use domain::{Code, DEFAULT_LIMITS, Stage, default_workflow, ensure, registered_check};
use jsjson::{Object, Value, obj};
use loop_records::{check_object, workflow_object};
use platform::{
    ACTIVE_SOURCE_PROVIDERS, Entity, capabilities_object, ensure_no_project_secret, membership_id, random_uuid,
};
use profile::validated_workflow;
use records::{Entry, put, required};

use crate::project_input::{ProjectInput, Reconnection};
use crate::projects::Projects;

/// The name of the profile a project starts with.
const FIRST_PROFILE: &str = "기본 프로파일";

/// The stages a project's first profile runs.
const FIRST_STAGES: [Stage; 5] =
    [Stage::Baseline, Stage::Ontology, Stage::Analysis, Stage::Decision, Stage::Change];

/// The members of a step of a project's first workflow, in the order its record keeps them.
const FIRST_STEP_MEMBERS: [&str; 13] = [
    "purpose",
    "responsibility",
    "inputs",
    "outputs",
    "preconditions",
    "stopRules",
    "id",
    "stage",
    "requiredChecks",
    "contextIds",
    "ruleIds",
    "adrPaths",
    "decisionIds",
];

impl Projects {
    /// Connects a project. Only an installation operator may, only to an origin the installation allows, and only after
    /// the provider confirmed read access with the given credential; nothing is stored before. The project starts with the
    /// default profile (the registered checks and required CI as given, default limits), manual review mode and the ontology
    /// as asked, on by default, and its credential is sealed apart from its data. A project or profile record with that
    /// credential, or a value the installation registered, in any of its text is refused with `invalid_input`, and nothing
    /// is stored.
    pub async fn create(&self, ctx: &Ctx, actor_id: &str, input: &Value) -> Result<Entry<Project>> {
        let input = &ProjectInput::read(input)?;
        self.ensure_operator(ctx, actor_id).await?;
        let context = &*self.context;
        ensure(context.origins.contains(&input.origin), Code::InvalidInput)?;
        let asked = SourceConnection {
            origin: input.origin.clone(),
            repository: input.repository.clone(),
            branch: input.branch.clone(),
            ..SourceConnection::new(input.provider)
        };
        let target = Target { connection: &asked, required_ci: &input.required_ci };
        let probe = self.probe(ctx, target, &input.credential).await?;
        ensure(probe.capabilities.read == Some(true), Code::ProviderDenied)?;

        let (id, credential_id) = (&random_uuid()?, &random_uuid()?);
        let profile = context.new_entity(id)?;
        let project = &project_record(&context.entity(id, id), input, &probe, &profile.id, credential_id);
        let profile = &profile_record(&profile, input);
        validated_workflow(profile)?;
        let store = &*context.store;
        let write = context.write(ctx, actor_id, id, "project.created", id, |ctx| async move {
            self.ensure_operator(&ctx, actor_id).await?;
            store.save_secret(&ctx, id, credential_id, &input.credential).await?;
            let texts = obj! { "project" => project, "profile" => profile };
            ensure_no_project_secret(&ctx, store, id, &texts.into()).await?;
            put::<Profile>(&ctx, store, profile.clone(), 0.0).await?;
            let membership = context.entity(id, membership_id(id, actor_id)).object();
            let membership = membership.with("userId", actor_id).with("role", Role::Admin.as_str());
            put::<cstore::Membership>(&ctx, store, membership, 0.0).await?;
            put::<Project>(&ctx, store, project.clone(), 0.0).await
        });
        write.await
    }

    async fn ensure_operator(&self, ctx: &Ctx, actor_id: &str) -> Result<()> {
        ensure(self.context.user(ctx, actor_id).await?.operator, Code::Forbidden)
    }

    /// An administrator's reconnection of the project (`input` holds the project's revision, the branch, and optionally a
    /// replacement credential of the connection's provider). It preserves repository identity: the provider must answer for
    /// the same repository with read access. It retires what rests on the old branch or credential: the adopted baseline goes
    /// stale and unfinished runs are asked to stop. A branch that holds one of the project's secrets, a replacement
    /// credential included, is refused with `invalid_input`, and neither the connection nor the replacement is stored.
    pub async fn reconnect(&self, ctx: &Ctx, actor_id: &str, id: &str, input: &Value) -> Result<Entry<Project>> {
        let input = Reconnection::read(input)?;
        let (context, store) = (&*self.context, &*self.context.store);
        let observed = context.project(ctx, actor_id, id, Role::Admin).await?;
        let connection = &observed.connection;
        ensure(ACTIVE_SOURCE_PROVIDERS.contains(&connection.provider), Code::NotReady)?;
        let (revision, branch) = (input.revision, &input.branch.clone());
        let replacement = &input.replacement(connection.provider)?;
        let credential = match replacement {
            Some(credential) => credential.clone(),
            None => store.secret(ctx, id, &connection.credential_id).await?,
        };
        // Refused before the provider is asked about it.
        ensure_no_project_secret(ctx, store, id, &branch.into()).await?;
        let profile = required::<Profile>(ctx, store, &observed.profile_id).await?.value;
        let asked = SourceConnection { branch: branch.clone(), ..connection.clone() };
        let target = Target { connection: &asked, required_ci: &profile.required_ci };
        let probe = &self.probe(ctx, target, &credential).await?;
        let is_same_repository = probe.repository_id == connection.repository_id;
        ensure(is_same_repository && probe.capabilities.read == Some(true), Code::ProviderDenied)?;

        let write = context.write(ctx, actor_id, id, "project.reconnected", id, |ctx| async move {
            let current = self.administered(&ctx, actor_id, id).await?;
            ensure(current.value.revision == revision, Code::Conflict)?;
            let credential_id = match replacement {
                Some(credential) => {
                    let credential_id = random_uuid()?;
                    store.save_secret(&ctx, id, &credential_id, credential).await?;
                    credential_id
                }
                None => current.value.connection.credential_id.clone(),
            };
            let connection = current.object().object("connection").cloned().unwrap_or_default();
            let connection = connection
                .with("branch", branch)
                .with("credentialId", credential_id)
                .with("capabilities", capabilities_object(&probe.capabilities));
            let reconnected = current.object().clone().with("connection", connection);
            let reconnected = reconnected.with("status", ProjectStatus::Active.as_str());
            let reconnected = self.with_epoch_moved(reconnected, &current.value);
            // A branch is used as written, so one holding a secret is refused rather than redacted.
            ensure_no_project_secret(&ctx, store, id, &(&reconnected).into()).await?;
            self.retire_baseline(&ctx, &current.value, BaselineInvalidatedBy::Connection).await?;
            let unfinished =
                [RunStatus::Queued, RunStatus::Running, RunStatus::AwaitingUser, RunStatus::AwaitingExternal];
            self.cancel_runs(&ctx, id, &unfinished).await?;
            put(&ctx, store, reconnected, revision).await
        });
        write.await
    }
}

fn project_record(
    entity: &Entity,
    input: &ProjectInput,
    probe: &ProbeResult,
    profile_id: &str,
    credential_id: &str,
) -> Object {
    let connection = obj! {
        "provider" => input.provider.as_str(),
        "origin" => &input.origin,
        "repository" => &probe.repository,
        "repositoryId" => &probe.repository_id,
        "cloneUrl" => &probe.clone_url,
        "branch" => &input.branch,
        "credentialId" => credential_id,
        "capabilities" => capabilities_object(&probe.capabilities),
    };
    entity
        .object()
        .with("name", &input.name)
        .with("connection", connection)
        .with("status", ProjectStatus::Active.as_str())
        .with("profileId", profile_id)
        .with("baselineId", Value::Null)
        .with("ontologyEnabled", input.ontology_enabled)
        .with("authorityEpoch", 1)
}

fn profile_record(entity: &Entity, input: &ProjectInput) -> Object {
    let limits = obj! { "activeMs" => DEFAULT_LIMITS.active_ms, "rounds" => DEFAULT_LIMITS.rounds };
    entity
        .object()
        .with("name", FIRST_PROFILE)
        .with("checks", input.checks.iter().map(check_object).collect::<Value>())
        .with("requiredCi", input.required_ci.as_slice())
        .with("limits", limits)
        .with("stages", FIRST_STAGES.iter().map(|stage| stage.as_str()).collect::<Value>())
        .with("workflow", first_workflow(&input.checks))
        .with("harnessInstructions", "")
        .with("extensions", Value::Array(Vec::new()))
        .with("compatible", true)
        .with("validated", true)
        .with("parentId", Value::Null)
}

/// The workflow the first stages and the registered checks generate, as a project's first profile records it.
fn first_workflow(checks: &[DevelopmentCheck]) -> Object {
    let checks: Vec<_> = checks.iter().map(registered_check).collect();
    let mut workflow = workflow_object(&default_workflow(&FIRST_STAGES, &checks));
    let steps = workflow.get_mut("steps").and_then(Value::as_array_mut).into_iter().flatten();
    for step in steps {
        *step = FIRST_STEP_MEMBERS.iter().map(|key| (*key, step.member(key))).collect::<Object>().into();
    }
    workflow
}
