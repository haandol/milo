//! The activation of a bundle: every target at once, or none.

use std::collections::HashMap;

use base::Result;
use cruntime::RuntimeSnapshot;
use cstore::{
    Analysis, Baseline, BaselineStatus, Benchmark, BenchmarkEffect, Evolution, EvolutionStatus, EvolutionTarget,
    EvolutionTargetKind, Ontology, OntologyStatus, Profile, Project, RequestKind, Review, ReviewKind, WorkRequest,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Raw, Value, obj};
use loop_records::{ProfileSwitch, owned, record_deactivations};
use platform::{Context, StateStore, ensure_active, source_credential};
use profile::{ensure_workflow_compatible, validated_workflow};
use records::input::{positive_integer, strict_object};
use records::{Entry, put, required};
use workscope::scope;

use crate::Evolutions;
use crate::activated_candidates::Combination;
use crate::evolutions::{request_of, target_of};

/// What an activation states: the revisions the activator saw, and whether they know that the comparison did not confirm
/// an effect.
#[derive(Clone, Copy)]
struct Stated {
    revision: f64,
    project_revision: f64,
    acknowledges_unconfirmed: bool,
}

impl Stated {
    fn read(input: &Value) -> Result<Stated> {
        let input = strict_object(input, &["revision", "projectRevision", "acknowledgeUnconfirmed"])?;
        Ok(Stated {
            revision: positive_integer(input, "revision")?,
            project_revision: positive_integer(input, "projectRevision")?,
            acknowledges_unconfirmed: match input.member("acknowledgeUnconfirmed") {
                Value::Undefined => false,
                acknowledged => acknowledged.as_bool().ok_or(Code::InvalidInput)?,
            },
        })
    }
}

/// What was read before the transaction that adopts a bundle.
struct Observed {
    /// The comparison a pattern review's bundle rests on.
    comparison: Option<Benchmark>,
    /// The repository at the current version of its branch.
    snapshot: RuntimeSnapshot,
}

/// The confirmed records of a bundle's targets by their ids, as they were before the activation.
pub(crate) type Candidates = HashMap<String, Raw>;

impl Evolutions {
    /// Adopts every target of the bundle at once, at the bundle and project revisions the activator saw. The input is
    /// `{revision, projectRevision, acknowledgeUnconfirmed?}`. An adopted bundle answers as it is.
    ///
    /// Provider reads precede the transaction: the branch's current version and its complete snapshot, then the version
    /// again to see that it did not move. In the transaction every target must still be exactly what its owner confirmed, the
    /// baseline the adopted one at that version, a model target free of problems on it, the request's analysis preview valid
    /// on it, and the profile and decisions activate in the order they depend on each other. A pattern review's candidate
    /// activates only after its comparison showed no regression and no weakening (`not_ready`), and the bundle records that
    /// comparison and who acknowledged an unconfirmed effect. A failure leaves every member as it was, and work in flight
    /// keeps the inputs it was fixed with.
    pub async fn activate(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let stated = Stated::read(input)?;
        let context = &*self.context;
        let store = &*context.store;
        let bundle = owned::<Evolution>(ctx, store, project_id, id).await?;
        let project = self.activator(ctx, actor_id, &bundle.value).await?;
        ensure_active(&project)?;
        if bundle.value.status == EvolutionStatus::Adopted {
            return Ok(bundle);
        }
        let is_current = bundle.value.revision == stated.revision && project.revision == stated.project_revision;
        ensure(is_current, Code::Conflict)?;
        let benchmarks = &self.ports.benchmarks;
        let problems = benchmarks.activation_problems(ctx, id, stated.acknowledges_unconfirmed).await?;
        ensure(problems.is_empty(), Code::NotReady)?;
        let review = required::<Review>(ctx, store, &bundle.value.review_id).await?.value;
        let comparison = match review.kind {
            ReviewKind::Pattern => benchmarks.comparison_of(ctx, id).await?,
            _ => None,
        };
        self.ensure_request_open(ctx, &bundle.value).await?;
        let snapshot = self.current_snapshot(ctx, actor_id, &project).await?;

        let observed = &Observed { comparison, snapshot };
        let adopted = context.write(ctx, actor_id, project_id, "evolution.adopted", id, |ctx| async move {
            self.adopt(&ctx, actor_id, project_id, id, stated, observed).await
        });
        adopted.await
    }

    /// The complete snapshot of the project's branch, which did not move while it was read.
    async fn current_snapshot(&self, ctx: &Ctx, actor_id: &str, project: &Project) -> Result<RuntimeSnapshot> {
        let context = &*self.context;
        let before = context.current_source(ctx, actor_id, &project.id).await?;
        let connection = &project.connection;
        let credential = context.store.secret(ctx, &project.id, &connection.credential_id).await?;
        let source = context.source.as_deref().ok_or(Code::NotReady)?;
        let snapshot = source.snapshot(ctx, connection, &source_credential(credential), &before.branch_sha).await?;
        ensure(snapshot.complete && snapshot.sha == before.branch_sha, Code::NotReady)?;
        let after = context.current_source(ctx, actor_id, &project.id).await?;
        ensure(after.branch_sha == before.branch_sha, Code::Conflict)?;
        Ok(snapshot)
    }

    /// Adopts the bundle in the caller's transaction, checking again everything that was checked before it.
    async fn adopt(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        stated: Stated,
        observed: &Observed,
    ) -> Result<Entry<Evolution>> {
        let context = &*self.context;
        let store = &*context.store;
        let snapshot = &observed.snapshot;
        let bundle_entry = required::<Evolution>(ctx, store, id).await?;
        let bundle = &bundle_entry.value;
        ensure_active(&self.activator(ctx, actor_id, bundle).await?)?;
        let project_entry = required::<Project>(ctx, store, project_id).await?;
        let project = &project_entry.value;
        let is_current = project.revision == stated.project_revision && bundle.revision == stated.revision;
        ensure(is_current && bundle.status == EvolutionStatus::Proposed, Code::Conflict)?;
        self.ensure_basis_holds(ctx, bundle).await?;
        ensure(is_reviewed(ctx, store, bundle).await?, Code::Conflict)?;
        self.ensure_request_open(ctx, bundle).await?;
        let candidates = self.confirmed_candidates(ctx, bundle).await?;

        let mut baseline = adopted_baseline(ctx, store, project, &snapshot.sha).await?;
        let baseline_target = target_of(bundle, EvolutionTargetKind::Baseline);
        ensure(baseline_target.is_none_or(|target| target.id == baseline.value.id), Code::NotReady)?;
        let model_target = target_of(bundle, EvolutionTargetKind::Ontology);
        if let Some(target) = model_target {
            ensure(project.ontology_enabled, Code::NotReady)?;
            let candidate = Entry::<Ontology>::read(candidate_of(&candidates, target)?)?;
            baseline = adopt_model(ctx, context, actor_id, baseline, &candidate, snapshot).await?;
        }
        let profile_target = target_of(bundle, EvolutionTargetKind::Profile);
        if let (Some(preview), Some(request_id)) =
            (bundle_entry.object().object("analysisPreview"), request_of(bundle))
        {
            let profile = match profile_target {
                Some(target) => Entry::<Profile>::read(candidate_of(&candidates, target)?)?,
                None => required::<Profile>(ctx, store, &project.profile_id).await?,
            };
            let judged = Judged { project, baseline: &baseline.value, profile: &profile.value, snapshot };
            apply_analysis(ctx, context, request_id, preview, judged).await?;
        }

        let profile_id = profile_target.map_or(&project.profile_id, |target| &target.id);
        let next_project = project_entry
            .object()
            .clone()
            .with("profileId", profile_id)
            .with("evolutionId", &bundle.id)
            .with("authorityEpoch", project.authority_epoch + 1.0)
            .with("updatedAt", context.now());
        let next_project = Entry::<Project>::read(next_project.to_json().into())?;
        let next = Combination { project, next_project: &next_project.value, baseline: &baseline, snapshot };
        self.activate_candidates(ctx, bundle, &candidates, next).await?;
        put::<Project>(ctx, store, next_project.object().clone(), project.revision).await?;
        // An activated improvement batch whose definition this bundle's profile replaces is superseded.
        let switch = ProfileSwitch { project_id, from: &project.profile_id, to: profile_id, actor_id };
        record_deactivations(ctx, context, switch).await?;
        if let Some(request_id) = request_of(bundle) {
            let request = required::<WorkRequest>(ctx, store, request_id).await?;
            let record = request.object().clone().with("state", "received").with("updatedAt", context.now());
            put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
        }
        if model_target.is_some() {
            // Other requests that rely on meaning the activated model states differently move to confirmation.
            (self.ports.reconfirm_meaning)(ctx, project_id, actor_id).await?;
        }

        let ontology_id = baseline.value.ontology_id.as_ref().filter(|_| project.ontology_enabled);
        let mut activation = obj! {
            "baselineId" => &baseline.value.id,
            "ontologyId" => Value::or_null(ontology_id),
            "profileId" => profile_id,
            "sourceSha" => &snapshot.sha,
        };
        if let Some(comparison) = &observed.comparison
            && let Some(effect) = comparison.effect
        {
            activation.set("comparison", comparison_object(comparison, effect, actor_id, context.now()));
        }
        let record = bundle_entry
            .object()
            .clone()
            .with("status", EvolutionStatus::Adopted.as_str())
            .with("adoptedBy", actor_id)
            .with("adoptedAt", context.now())
            .with("activation", activation)
            .with("updatedAt", context.now());
        let adopted = put::<Evolution>(ctx, store, record, bundle.revision).await?;

        let profile = required::<Profile>(ctx, store, profile_id).await?;
        let workflow = validated_workflow(profile.object())?;
        let approvals = &*self.ports.approvals;
        let project = &next_project.value;
        ensure_workflow_compatible(ctx, context, approvals, project, Some(&workflow), Some(snapshot)).await?;
        self.ensure_decisions_ready(ctx, bundle).await?;
        Ok(adopted)
    }

    /// The records of the bundle's targets, each exactly what the bundle names and confirmed as such by an enabled user who
    /// may confirm it still (`not_ready` without a confirmation).
    async fn confirmed_candidates(&self, ctx: &Ctx, bundle: &Evolution) -> Result<Candidates> {
        let mut candidates = Candidates::new();
        for target in &bundle.targets {
            let record = self.ports.review.exact_target(ctx, &bundle.project_id, target).await?;
            candidates.insert(target.id.clone(), record);
            let mut approvals = bundle.approvals.iter();
            let approval =
                approvals.find(|approval| approval.target_id == target.id && approval.digest == target.digest);
            let confirmer = self.context.user(ctx, &approval.ok_or(Code::NotReady)?.actor_id).await?;
            self.target_owner(ctx, &confirmer.id, bundle, target).await?;
        }
        Ok(candidates)
    }

    /// Refuses the activation while the bundle's request, as it leaves it, has or needs decisions that are not approved, no
    /// longer hold or do not cover its scope.
    async fn ensure_decisions_ready(&self, ctx: &Ctx, bundle: &Evolution) -> Result<()> {
        let Some(request_id) = request_of(bundle) else { return Ok(()) };
        let request = required::<WorkRequest>(ctx, &*self.context.store, request_id).await?;
        let needs_decision = |analysis: &Analysis| {
            analysis.contract_changes || matches!(analysis.kind, RequestKind::Feature | RequestKind::ContractChange)
        };
        let rests_on_decisions =
            !request.value.decision_ids.is_empty() || request.value.analysis.as_ref().is_some_and(needs_decision);
        let is_ready = !rests_on_decisions || self.ports.approvals.request_decisions_ready(ctx, &request).await?;
        ensure(is_ready, Code::NotReady)
    }
}

pub(crate) fn candidate_of(candidates: &Candidates, target: &EvolutionTarget) -> Result<Raw> {
    Ok(candidates.get(&target.id).cloned().ok_or(Code::InternalError)?)
}

/// Whether the bundle's review is still the one it was prepared from.
async fn is_reviewed(ctx: &Ctx, store: &dyn StateStore, bundle: &Evolution) -> Result<bool> {
    let review = required::<Review>(ctx, store, &bundle.review_id).await?.value;
    Ok(review.revision == bundle.review_revision
        && review.evidence_digest == bundle.evidence_digest
        && review.assessment.is_some())
}

/// The project's baseline, adopted at the version (`not_ready` otherwise): changes of repository documents are adopted
/// through a pull request that a person merges first.
async fn adopted_baseline(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    version: &str,
) -> Result<Entry<Baseline>> {
    let id = project.baseline_id.as_deref().filter(|id| !id.is_empty()).ok_or(Code::NotReady)?;
    let baseline = required::<Baseline>(ctx, store, id).await?;
    let Baseline { status, adopted_by, adopted_sha, .. } = &baseline.value;
    let is_adopted = *status == BaselineStatus::Adopted
        && adopted_by.as_deref().is_some_and(|adopter| !adopter.is_empty())
        && adopted_sha.as_deref() == Some(version);
    ensure(is_adopted, Code::NotReady)?;
    Ok(baseline)
}

/// Adopts the business-model candidate as the baseline's model, and answers the baseline that names it.
async fn adopt_model(
    ctx: &Ctx,
    context: &Context,
    actor_id: &str,
    baseline: Entry<Baseline>,
    candidate: &Entry<Ontology>,
    snapshot: &RuntimeSnapshot,
) -> Result<Entry<Baseline>> {
    let store = &*context.store;
    let model = &candidate.value;
    let is_ready = model.baseline_id == baseline.value.id
        && model.source_sha == snapshot.sha
        && model.status == OntologyStatus::Candidate
        && model.uncertainties.is_empty()
        && scope::business_model_problems(model, snapshot).is_empty();
    ensure(is_ready, Code::NotReady)?;
    let record = candidate
        .object()
        .clone()
        .with("status", OntologyStatus::Adopted.as_str())
        .with("adoptedBy", actor_id)
        .with("updatedAt", context.now());
    put::<Ontology>(ctx, store, record, model.revision).await?;
    let record = baseline.object().clone().with("ontologyId", &model.id).with("updatedAt", context.now());
    put::<Baseline>(ctx, store, record, baseline.value.revision).await
}

/// What a request's analysis preview is judged on.
struct Judged<'a> {
    project: &'a Project,
    baseline: &'a Baseline,
    profile: &'a Profile,
    snapshot: &'a RuntimeSnapshot,
}

/// Makes the bundle's preview the request's analysis, once its scope is valid on the activated combination (`not_ready`).
async fn apply_analysis(
    ctx: &Ctx,
    context: &Context,
    request_id: &str,
    preview: &Object,
    judged: Judged<'_>,
) -> Result<()> {
    let Judged { project, baseline, profile, snapshot } = judged;
    let store = &*context.store;
    let request = required::<WorkRequest>(ctx, store, request_id).await?;
    let ontology_id = baseline.ontology_id.as_deref().filter(|id| project.ontology_enabled && !id.is_empty());
    let model = match ontology_id {
        Some(id) => Some(required::<Ontology>(ctx, store, id).await?.value),
        None => None,
    };
    let record = preview
        .clone()
        .with("baselineRevision", baseline.revision)
        .with("ontologyRevision", Value::or_null(model.as_ref().map(|model| model.revision)));
    let analysis: Analysis = jsjson::from_value((&record).into())?;
    let judged = scope::Context {
        snapshot,
        baseline_id: &baseline.id,
        ontology_enabled: project.ontology_enabled,
        ontology: model.as_ref(),
        affected_paths: &analysis.affected_paths,
        importance: analysis.importance,
        checks: &profile.checks,
        statement: None,
        approved_scope: None,
    };
    let is_unproven_bug =
        analysis.kind == RequestKind::Bug && !scope::bug_discrepancy_problems(&analysis, snapshot).is_empty();
    let is_valid = scope::problems(analysis.work_scope.as_ref(), &judged).is_empty() && !is_unproven_bug;
    ensure(is_valid, Code::NotReady)?;
    let record = request.object().clone().with("analysis", record).with("updatedAt", context.now());
    put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
    Ok(())
}

/// The comparison an activation rests on, with who activated it knowing that its effect is unconfirmed.
fn comparison_object(comparison: &Benchmark, effect: BenchmarkEffect, actor_id: &str, now: i64) -> Object {
    let is_unconfirmed = effect == BenchmarkEffect::Unconfirmed;
    obj! {
        "benchmarkId" => &comparison.id,
        "effect" => effect.as_str(),
        "acknowledgedBy" => Value::or_null(is_unconfirmed.then_some(actor_id)),
        "acknowledgedAt" => Value::or_null(is_unconfirmed.then_some(now)),
    }
}
