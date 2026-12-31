//! The revisions of a project's profile and the selection of the active one.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use cruntime::Workflow;
use cstore::{BaselineInvalidatedBy, FactoryDefinitionRecord, Profile, Project, Role};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, ensure};
use factory_loop_domain::{BATCH_DEFINITION_HELD_REASON, BatchDefinitionHeld, CommitAncestry};
use jsjson::Object;
use loop_records::{ProfileSwitch, batch_pulls_to_read, is_definition_held, record_deactivations, workflow_object};
use platform::{Context, source_credential};
use profile::{
    DefinitionProjects, HeldDefinition, RecordProposal, ensure_candidate_content, ensure_independent_adoption,
    ensure_no_extensions, ensure_workflow_compatible, factory_definition_record_id, validated_workflow,
    workflow_source,
};
use profile_candidate::parse_candidate;
use records::{Entry, put, required, stored, string_list};

use crate::projects::Projects;

impl Projects {
    /// An administrator's own revision of the project's profile (`input` is the profile without its record members), stored
    /// at the project revision `expected`. It never sets factory settings, which come from the repository's `MILO.md`: they
    /// carry over from the profile it revises (its `parentId`, when that is the project's), and so does template treatment,
    /// only for instructions it carries on unchanged, so text an administrator writes stays plain.
    pub async fn revise(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        input: &Object,
        expected: f64,
    ) -> Result<Entry<Profile>> {
        self.context.project(ctx, actor_id, id, Role::Admin).await?;
        let revised = match input.text("parentId") {
            parent_id if parent_id.is_empty() => None,
            parent_id => stored::<Profile>(ctx, &*self.context.store, &parent_id).await?,
        };
        let revised = revised.filter(|revised| revised.value.project_id == id);
        let mut candidate = input.clone();
        if let Some(revised) = revised.as_ref().filter(|revised| revised.object().truthy("factory")) {
            candidate.set("factory", revised.object().member("factory"));
        }
        let carries_template = revised.is_some_and(|revised| {
            revised.value.instructions_template == Some(true)
                && input
                    .string("harnessInstructions")
                    .is_some_and(|text| text == *revised.value.harness_instructions)
        });
        candidate.set("instructionsTemplate", carries_template);
        let store_alone = |_: Ctx, _: String| async { Ok(()) };
        let (profile, ()) = self.store_candidate(ctx, actor_id, id, &candidate, expected, store_alone).await?;
        Ok(profile)
    }

    /// Stores a validated profile candidate for the project at its revision `expected`. `alongside` runs in the same
    /// transaction once the candidate is stored, with its id, so what must go with it holds or fails with it.
    async fn store_candidate<T, Fut>(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        candidate: &Object,
        expected: f64,
        alongside: impl Fn(Ctx, String) -> Fut + Send + Sync,
    ) -> Result<(Entry<Profile>, T)>
    where
        Fut: Future<Output = Result<T>> + Send,
        T: Send,
    {
        let context = &*self.context;
        let observed = context.project(ctx, actor_id, id, Role::Admin).await?;
        ensure(observed.revision == expected, Code::Conflict)?;
        let candidate = &parse_candidate(&candidate.into()).map_err(|_| Code::InvalidInput)?;
        ensure_no_extensions(&string_list(candidate.member("extensions")))?;
        let workflow = &validated_workflow(candidate)?;
        let snapshot = &workflow_source(ctx, context, actor_id, &observed, Some(workflow)).await?;
        let alongside = &alongside;
        let write = context.write(ctx, actor_id, id, "profile.created", id, |ctx| async move {
            let store = &*context.store;
            let project = context.project(&ctx, actor_id, id, Role::Admin).await?;
            ensure(project.revision == expected, Code::Conflict)?;
            ensure_candidate_content(&ctx, context, id, candidate).await?;
            if let Some(parent_id) = candidate.string("parentId") {
                let parent = required::<Profile>(&ctx, store, &parent_id.well_formed()).await?;
                ensure(parent.value.project_id == id, Code::NotFound)?;
            }
            let approvals = &self.approvals;
            ensure_workflow_compatible(&ctx, context, approvals, &project, Some(workflow), snapshot.as_ref())
                .await?;
            let mut profile = context.new_entity(id)?.object();
            profile.extend(candidate.iter());
            let profile = profile.with("workflow", recorded_workflow(workflow));
            let profile = profile.with("compatible", true).with("validated", true);
            let profile = put::<Profile>(&ctx, store, profile, 0.0).await?;
            let recorded = alongside(ctx.clone(), profile.value.id.clone()).await?;
            Ok((profile, recorded))
        });
        write.await
    }

    /// An administrator's selection of the stored profile at the project revision `expected`.
    ///
    /// Selection judges the reviewed candidate again by the current authority and evidence without rewriting frozen runs; a
    /// target of a pending coordinated change is not selected on its own. A definition an improvement batch changed is
    /// never selected here, before or after its comparison: only that batch's bundle activates it. In the same transaction
    /// an activated improvement batch whose definition it replaces stops being adopted, rolled back when the selection is
    /// the profile that batch replaced and superseded otherwise, and an adopted baseline reviewed under other harness
    /// instructions goes stale. The commit history the judgement of a hold needs is read from the provider before the
    /// transaction; the judgement inside it reads none, and what it would need beyond that is unknown.
    pub async fn activate_profile(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        id: &str,
        profile_id: &str,
        expected: f64,
    ) -> Result<Entry<Project>> {
        let (context, store) = (&*self.context, &*self.context.store);
        let observed = context.project(ctx, actor_id, id, Role::Admin).await?;
        ensure(observed.revision == expected, Code::Conflict)?;
        let reviewed = &required::<Profile>(ctx, store, profile_id).await?;
        ensure_independent_adoption(ctx, context, id, profile_id).await?;
        ensure(reviewed.value.project_id == id, Code::NotFound)?;
        // An extension reference is the reason shown, whatever else the stored profile lacks.
        ensure_no_extensions(&reviewed.value.extensions)?;
        ensure(reviewed.value.compatible && reviewed.value.validated, Code::NotReady)?;
        let history = &ReadHistory::default();
        self.ensure_selectable(ctx, &reviewed.value, &history.of(ctx, context, id)).await?;
        let workflow = &validated_workflow(reviewed.object())?;
        let snapshot = &workflow_source(ctx, context, actor_id, &observed, Some(workflow)).await?;
        let write = context.write(ctx, actor_id, id, "profile.activated", profile_id, |ctx| async move {
            let project = self.administered(&ctx, actor_id, id).await?;
            ensure(project.value.revision == expected, Code::Conflict)?;
            let profile = required::<Profile>(&ctx, store, profile_id).await?.value;
            ensure_independent_adoption(&ctx, context, id, profile_id).await?;
            ensure(profile.project_id == id, Code::NotFound)?;
            ensure(profile.revision == reviewed.value.revision, Code::Conflict)?;
            ensure(profile.compatible && profile.validated, Code::NotReady)?;
            ensure_no_extensions(&profile.extensions)?;
            self.ensure_selectable(&ctx, &profile, history).await?;
            let approvals = &self.approvals;
            ensure_workflow_compatible(&ctx, context, approvals, &project.value, Some(workflow), snapshot.as_ref())
                .await?;
            let replaced = &project.value.profile_id;
            let previous = required::<Profile>(&ctx, store, replaced).await?.value;
            let switch = ProfileSwitch { project_id: id, from: replaced, to: profile_id, actor_id };
            record_deactivations(&ctx, context, switch).await?;
            if previous.harness_instructions != profile.harness_instructions {
                self.retire_baseline(&ctx, &project.value, BaselineInvalidatedBy::Harness).await?;
            }
            let selected = project.object().clone().with("profileId", profile_id);
            put(&ctx, store, self.with_epoch_moved(selected, &project.value), expected).await
        });
        write.await
    }

    /// Refuses ([`BatchDefinitionHeld`]) a profile that holds a factory definition an improvement batch changed, judged
    /// against the default branch's definition as Milo last recorded it: the observation that recorded it read the
    /// batches' pull requests first, and what a batch's commits wrote is held whatever Milo recorded of its pull request.
    async fn ensure_selectable(&self, ctx: &Ctx, profile: &Profile, ancestry: &dyn CommitAncestry) -> Result<()> {
        let Some(source) = profile.source.get().filter(|source| source.path == FACTORY_PATH) else {
            return Ok(());
        };
        let store = &*self.context.store;
        let record_id = factory_definition_record_id(&profile.project_id);
        let recorded = stored::<FactoryDefinitionRecord>(ctx, store, &record_id).await?;
        let definition = HeldDefinition {
            digest: source.digest.clone(),
            profile_id: Some(profile.id.clone()),
            branch_digest: recorded.and_then(|recorded| recorded.value.digest),
            content_digest: source.content_digest.clone(),
        };
        if is_definition_held(ctx, store, &profile.project_id, &definition, ancestry).await? {
            return Err(Error::new(BatchDefinitionHeld));
        }
        Ok(())
    }
}

#[async_trait]
impl DefinitionProjects for Projects {
    async fn propose(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        candidate: &Object,
        expected: f64,
        record: &RecordProposal<'_>,
    ) -> Result<Entry<FactoryDefinitionRecord>> {
        let (_, recorded) = self.store_candidate(ctx, actor_id, project_id, candidate, expected, record).await?;
        Ok(recorded)
    }

    async fn definition_hold(
        &self,
        ctx: &Ctx,
        project_id: &str,
        definition: &HeldDefinition,
    ) -> Result<Option<String>> {
        let (context, history) = (&*self.context, ReadHistory::default());
        let ancestry = history.of(ctx, context, project_id);
        let is_held = is_definition_held(ctx, &*context.store, project_id, definition, &ancestry).await?;
        Ok(is_held.then(|| BATCH_DEFINITION_HELD_REASON.to_owned()))
    }

    async fn batch_pulls_to_read(&self, ctx: &Ctx, project_id: &str) -> Result<Vec<String>> {
        batch_pulls_to_read(ctx, &*self.context.store, project_id).await
    }
}

/// What the provider answered of a repository's history: whether a version's history holds a commit. By itself it asks
/// nothing, and a question that was not asked is unknown.
#[derive(Default)]
struct ReadHistory {
    answers: Mutex<HashMap<(String, String), Option<bool>>>,
}

impl ReadHistory {
    /// The history of the project's repository, asked of the provider where it was not asked before.
    fn of<'a>(&'a self, ctx: &'a Ctx, context: &'a Context, project_id: &'a str) -> ProviderHistory<'a> {
        ProviderHistory { read: self, ctx, context, project_id }
    }

    fn answer(&self, version: &str, commit: &str) -> Option<Option<bool>> {
        let answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.get(&(version.to_owned(), commit.to_owned())).copied()
    }
}

#[async_trait]
impl CommitAncestry for ReadHistory {
    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        Ok(self.answer(version, commit).flatten())
    }
}

struct ProviderHistory<'a> {
    read: &'a ReadHistory,
    ctx: &'a Ctx,
    context: &'a Context,
    project_id: &'a str,
}

#[async_trait]
impl CommitAncestry for ProviderHistory<'_> {
    async fn contains(&self, version: &str, commit: &str) -> Result<Option<bool>> {
        if let Some(answer) = self.read.answer(version, commit) {
            return Ok(answer);
        }
        let (ctx, store) = (self.ctx, &*self.context.store);
        let project = required::<Project>(ctx, store, self.project_id).await?.value;
        let credential = store.secret(ctx, self.project_id, &project.connection.credential_id).await?;
        let source = self.context.source.as_deref().ok_or(Code::NotReady)?;
        let credential = source_credential(credential);
        let answer = source.contains_commit(ctx, &project.connection, &credential, version, commit).await?;
        let mut answers = self.read.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.insert((version.to_owned(), commit.to_owned()), answer);
        Ok(answer)
    }
}

/// A candidate's workflow as its profile records it: its steps name their checks without kind and time limit, which the
/// profile's own checks have.
fn recorded_workflow(workflow: &Workflow) -> Object {
    let mut workflow = workflow.clone();
    for check in workflow.steps.iter_mut().flat_map(|step| &mut step.required_checks) {
        check.kind = None;
        check.timeout_ms = None;
    }
    workflow_object(&workflow)
}
