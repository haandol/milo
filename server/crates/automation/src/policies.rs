//! The revisions of a project's tier rubric: drafted from tier-marked examples, activated once validated, paused and
//! archived.

use base::Result;
use connectors::source::Target;
use cstore::{Example, ExamplePurpose, Policy, PolicyStatus, Profile, Project, Role, TierRubric, User};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsStr, Object, Value, arr};
use platform::ensure_no_project_secret;
use records::input::{bounded_text, strict_object};
use records::{Entry, listed, put, required, unique};
use review_domain::{activation_problems, business_boundaries, derive_rubric};
use reviewtier::parse_tier_rubric;

use crate::automation::Automation;
use crate::written::rubric_object;

const MAX_NAME: usize = 200;
const SUPPLIED: &str = "사용자가 기준을 직접 입력했습니다. 도출 예시의 실제 수치: ";

/// A rubric revision a member asks for.
struct Proposal {
    name: String,
    training_ids: Vec<String>,
    /// The rubric to record instead of the derived one.
    rubric: Option<TierRubric>,
    parent_id: Option<String>,
}

impl Proposal {
    fn read(input: &Value) -> Result<Proposal> {
        let input = strict_object(input, &["name", "trainingIds", "rubric", "parentId"])?;
        let name = bounded_text(input.string("name"), 1, MAX_NAME)?.well_formed().into_owned();
        let ids = input.array("trainingIds").filter(|ids| !ids.is_empty()).ok_or(Code::InvalidInput)?;
        let rubric = match input.member("rubric") {
            Value::Undefined => None,
            rubric => Some(parse_tier_rubric(rubric).map_err(|_| Code::InvalidInput)?),
        };
        let parent_id = match input.member("parentId") {
            parent if parent.is_nullish() => None,
            parent => Some(text(parent)?),
        };
        Ok(Proposal { name, training_ids: ids.iter().map(text).collect::<Result<_>>()?, rubric, parent_id })
    }
}

fn text(value: &Value) -> Result<String> {
    let text = value.as_js().map(JsStr::well_formed);
    Ok(text.ok_or(Code::InvalidInput)?.into_owned())
}

impl Automation {
    /// Proposes a rubric revision from at least one tier-marked training example, or records a supplied one.
    ///
    /// A revision whose name or rubric holds one of the project's secrets is refused with `invalid_input`: its name, its
    /// category names, purposes, change types and globs reach every member, the review model and the tier comment on pull
    /// requests, and a redaction would change what they mean.
    pub async fn draft(&self, ctx: &Ctx, actor: &User, project_id: &str, input: &Value) -> Result<Entry<Policy>> {
        let proposal = &Proposal::read(input)?;
        let context = &*self.context;
        let drafting = context.write(ctx, &actor.id, project_id, "policy.drafted", project_id, |ctx| async move {
            let project = context.project(&ctx, &actor.id, project_id, Role::Contributor).await?;
            let policy = self.drafted(&ctx, &project, proposal).await?;
            ensure_no_project_secret(&ctx, &*context.store, project_id, &(&policy).into()).await?;
            put::<Policy>(&ctx, &*context.store, policy, 0.0).await
        });
        drafting.await
    }

    async fn drafted(&self, ctx: &Ctx, project: &Project, proposal: &Proposal) -> Result<Object> {
        let store = &*self.context.store;
        let training_ids = unique(proposal.training_ids.iter().cloned());
        let mut examples = Vec::with_capacity(training_ids.len());
        for id in &training_ids {
            examples.push(required::<Example>(ctx, store, id).await?.value);
        }
        let trains = |example: &Example| {
            example.project_id == project.id
                && example.purpose == ExamplePurpose::Training
                && example.tier.is_some()
        };
        ensure(examples.iter().all(trains), Code::InvalidInput)?;
        if let Some(parent_id) = proposal.parent_id.as_ref().filter(|id| !id.is_empty()) {
            let parent = required::<Policy>(ctx, store, parent_id).await?.value;
            ensure(parent.project_id == project.id, Code::NotFound)?;
        }
        let model = self.inputs.adopted_model(ctx, project).await?;
        let derived = derive_rubric(&examples, project.ontology_enabled, |example| {
            business_boundaries(example.remote.files.iter().map(|file| file.path.as_str()), model.as_ref())
        })?;
        let (rubric, rationale) = match &proposal.rubric {
            Some(supplied) => (supplied, format!("{SUPPLIED}{}", derived.rationale)),
            None => (&derived.rubric, derived.rationale),
        };
        let entity = self.context.new_entity(&project.id)?;
        Ok(entity
            .object()
            .with("name", &proposal.name)
            .with("status", PolicyStatus::Draft.as_str())
            .with("activatedBy", Value::Null)
            .with("rubric", rubric_object(rubric))
            .with("validatedReview", Value::Null)
            .with("trainingIds", training_ids)
            .with("validation", arr![])
            .with("validatedRulesDigest", Value::Null)
            .with("validatedContext", Value::Null)
            .with("underTier", false)
            .with("underCases", arr![])
            .with("unknownCases", Value::Null)
            .with("rationale", rationale)
            .with("parentId", Value::or_null(proposal.parent_id.as_ref())))
    }

    /// The revisions as a management screen shows them: each with the problems activation checks against the project's
    /// current under-tier record, and the cases its next validation must include.
    pub async fn views(&self, ctx: &Ctx, project_id: &str, policies: &[Entry<Policy>]) -> Result<Vec<Object>> {
        let record = self.under_tier_record(ctx, project_id).await?;
        let view = |policy: &Entry<Policy>| {
            let unknown = policy.value.unknown_cases.get().into_iter().flatten();
            let required = unique(unknown.chain(&record.cases).cloned());
            policy
                .object()
                .clone()
                .with("activationProblems", activation_problems(policy.object(), &record))
                .with("requiredCases", required)
        };
        Ok(policies.iter().map(view).collect())
    }

    /// Activates a validated rubric revision, for an administrator who reviewed it.
    ///
    /// Its validation must have a human-confirmed case for every tier the revision can judge, cases separate from the
    /// training examples, no under-tier and no unknown outcome, a confirmed low case judged low when the revision has a
    /// fast lane, every case that recorded an under-tier in the project, content no barred revision holds, and unchanged
    /// examples, inputs and rubric. The examples are the diffs their markings fixed, so no pull request is read again: one
    /// that moved or can no longer be read changes nothing, while a connection that can no longer read the repository
    /// refuses the activation. One rubric is active per project; the previous one is paused.
    pub async fn activate(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Policy>> {
        let context = &*self.context;
        let store = &*context.store;
        let project = context.project(ctx, &actor.id, project_id, Role::Admin).await?;
        self.activatable(ctx, project_id, id, revision).await?;
        self.ensure_readable(ctx, &project).await?;
        let activation = context.write(ctx, &actor.id, project_id, "policy.activated", id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let policy = self.activatable(&ctx, project_id, id, revision).await?;
            let record = self.under_tier_record(&ctx, project_id).await?;
            ensure(activation_problems(policy.object(), &record).is_empty(), Code::NotReady)?;
            let validated = self.validation_context(&ctx, project_id, &policy, None).await?;
            ensure(policy.value.validated_context.get() == Some(&validated), Code::NotReady)?;
            for other in listed::<Policy>(&ctx, store, Some(project_id)).await? {
                if other.value.id != id && other.value.status == PolicyStatus::Active {
                    self.set_status(&ctx, &other, PolicyStatus::Paused).await?;
                }
            }
            let active = policy
                .object()
                .clone()
                .with("status", PolicyStatus::Active.as_str())
                .with("activatedBy", &actor.id)
                .with("updatedAt", context.now());
            let active = put::<Policy>(&ctx, store, active, revision).await?;
            self.invalidate(&ctx, project_id).await?;
            Ok(active)
        });
        activation.await
    }

    /// The reviewed revision of the rubric while its status lets it be activated.
    async fn activatable(&self, ctx: &Ctx, project_id: &str, id: &str, revision: f64) -> Result<Entry<Policy>> {
        self.reviewed(ctx, project_id, id, revision, &[PolicyStatus::Draft, PolicyStatus::Paused]).await
    }

    /// The project's rubric while it is still at the revision its caller reviewed and has one of the statuses; `conflict`
    /// otherwise.
    async fn reviewed(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        revision: f64,
        statuses: &[PolicyStatus],
    ) -> Result<Entry<Policy>> {
        let policy = required::<Policy>(ctx, &*self.context.store, id).await?;
        ensure(policy.value.project_id == project_id, Code::NotFound)?;
        let is_reviewed = policy.value.revision == revision && statuses.contains(&policy.value.status);
        ensure(is_reviewed, Code::Conflict)?;
        Ok(policy)
    }

    /// Refuses a connection that no longer reads the repository it was made for.
    async fn ensure_readable(&self, ctx: &Ctx, project: &Project) -> Result<()> {
        let profile = required::<Profile>(ctx, &*self.context.store, &project.profile_id).await?.value;
        let credential = self.credential(ctx, project).await?;
        let target = Target { connection: &project.connection, required_ci: &profile.required_ci };
        let access = self.source()?.probe(ctx, target, &credential).await?;
        ensure(access.repository_id == project.connection.repository_id, Code::Conflict)?;
        ensure(access.capabilities.read == Some(true), Code::ProviderDenied)
    }

    /// Pauses the active rubric revision an administrator reviewed. Only the active revision is paused: a draft, a paused or
    /// an archived one is refused and stays as it is, so an archived revision never returns through a pause. Every open pull
    /// request is then judged again without a rubric, as high.
    pub async fn pause(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Policy>> {
        let context = &*self.context;
        let pausing = context.write(ctx, &actor.id, project_id, "policy.paused", id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let policy = self.reviewed(&ctx, project_id, id, revision, &[PolicyStatus::Active]).await?;
            self.retire(&ctx, &policy, PolicyStatus::Paused).await
        });
        pausing.await
    }

    /// Retires the reviewed revision of an active or paused rubric, with the same role and revision checks as activation. An
    /// archived revision is never activated again. Archiving the active rubric leaves the project without one, so every open
    /// pull request is judged again, as high.
    pub async fn archive(
        &self,
        ctx: &Ctx,
        actor: &User,
        project_id: &str,
        id: &str,
        revision: f64,
    ) -> Result<Entry<Policy>> {
        let context = &*self.context;
        let archiving = context.write(ctx, &actor.id, project_id, "policy.archived", id, |ctx| async move {
            context.project(&ctx, &actor.id, project_id, Role::Admin).await?;
            let statuses = [PolicyStatus::Active, PolicyStatus::Paused];
            let policy = self.reviewed(&ctx, project_id, id, revision, &statuses).await?;
            self.retire(&ctx, &policy, PolicyStatus::Archived).await
        });
        archiving.await
    }

    /// Gives the revision its new status; the active one leaves every open pull request to be judged again.
    async fn retire(&self, ctx: &Ctx, policy: &Entry<Policy>, status: PolicyStatus) -> Result<Entry<Policy>> {
        let retired = self.set_status(ctx, policy, status).await?;
        if policy.value.status == PolicyStatus::Active {
            self.invalidate(ctx, &policy.value.project_id).await?;
        }
        Ok(retired)
    }

    pub(crate) async fn set_status(
        &self,
        ctx: &Ctx,
        policy: &Entry<Policy>,
        status: PolicyStatus,
    ) -> Result<Entry<Policy>> {
        let next = policy.object().clone().with("status", status.as_str()).with("updatedAt", self.context.now());
        put::<Policy>(ctx, &*self.context.store, next, policy.value.revision).await
    }
}
