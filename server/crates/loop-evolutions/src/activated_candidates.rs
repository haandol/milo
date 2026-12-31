//! How the profile and decision candidates of a bundle become active.

use base::Result;
use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile, WorkflowReferences, WorkflowReferencesDecision};
use cstore::{
    Baseline, Decision, DecisionStatus, Evolution, EvolutionTarget, EvolutionTargetKind, FactorySource,
    FrozenDecision, Ontology, Profile, Project,
};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, ensure};
use jsjson::{JsStr, Object, Value, obj};
use loop_records::workflow_object;
use profile::{ensure_no_extensions, validated_workflow};
use profile_domain::{content_digest, definition_text};
use records::{Entry, object, put, required};
use requests::{AdoptionReference, adoption_prerequisite_object, assert_decision_scope, decision_adoptions};
use store::Kind;

use crate::Evolutions;
use crate::activation::{Candidates, candidate_of};

/// The combination a bundle's candidates become active on.
pub(crate) struct Combination<'a> {
    /// The project before the activation.
    pub project: &'a Project,
    /// The project as the activation leaves it.
    pub next_project: &'a Project,
    pub baseline: &'a Entry<Baseline>,
    /// The repository at the activated version.
    pub snapshot: &'a RuntimeSnapshot,
}

impl Evolutions {
    /// Activates the bundle's profile and decisions, each after those of the bundle it depends on; candidates that depend
    /// on each other in a circle are `not_ready`.
    pub(crate) async fn activate_candidates(
        &self,
        ctx: &Ctx,
        bundle: &Evolution,
        candidates: &Candidates,
        combination: Combination<'_>,
    ) -> Result<()> {
        let mut pending: Vec<(&EvolutionTarget, Object)> = Vec::new();
        for target in &bundle.targets {
            if matches!(target.kind, EvolutionTargetKind::Profile | EvolutionTargetKind::Decision) {
                pending.push((target, object(&candidate_of(candidates, target)?)?));
            }
        }
        while !pending.is_empty() {
            let waits = |dependency: &JsStr| pending.iter().any(|(target, _)| *dependency == *target.id);
            let next = pending
                .iter()
                .position(|(target, record)| !dependencies(target.kind, record).into_iter().any(waits));
            let (target, _) = pending.remove(next.ok_or(Code::NotReady)?);
            let candidate = candidate_of(candidates, target)?;
            match target.kind {
                EvolutionTargetKind::Profile => {
                    self.activate_profile(ctx, bundle, &Entry::read(candidate)?, &combination).await?;
                }
                _ => self.approve_decision(ctx, bundle, &Entry::read(candidate)?, &combination).await?,
            }
        }
        Ok(())
    }

    /// Activates the bundle's profile candidate.
    ///
    /// It keeps the active profile's checks, external CI and limits, references no extension, and has changed instructions
    /// in the repository at the activated version (`not_ready`). The references of its workflow are bound to the adopted
    /// baseline and model (`conflict`) and to the approved decisions.
    async fn activate_profile(
        &self,
        ctx: &Ctx,
        bundle: &Evolution,
        candidate: &Entry<Profile>,
        combination: &Combination<'_>,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let Combination { project, baseline, snapshot, .. } = combination;
        let current = required::<Profile>(ctx, store, &project.profile_id).await?;
        ensure(keeps_limits(&current, candidate), Code::NotReady)?;
        ensure_no_extensions(&candidate.value.extensions)?;
        let is_changed = candidate.value.harness_instructions != current.value.harness_instructions;
        let is_held = !is_changed || holds_instructions(snapshot, &candidate.value, &baseline.value);
        ensure(is_held, Code::NotReady)?;
        let mut workflow = validated_workflow(candidate.object())?;
        if let Some(references) = &mut workflow.references {
            self.bind_references(ctx, &bundle.project_id, references, combination).await?;
        }
        let record = candidate
            .object()
            .clone()
            .with("evolutionId", &bundle.id)
            .with("workflow", workflow_object(&workflow))
            .with("validated", true)
            .with("compatible", true)
            .with("updatedAt", context.now());
        put::<Profile>(ctx, store, record, candidate.value.revision).await?;
        Ok(())
    }

    /// Binds a workflow's references to the adopted baseline and model, which must be the ones it names, and to its
    /// decisions as they are approved now.
    async fn bind_references(
        &self,
        ctx: &Ctx,
        project_id: &str,
        references: &mut WorkflowReferences,
        combination: &Combination<'_>,
    ) -> Result<()> {
        let baseline = &combination.baseline.value;
        let named = &mut references.baseline;
        let is_current = named.id == baseline.id && named.source_sha == combination.snapshot.sha;
        ensure(is_current, Code::Conflict)?;
        named.revision = baseline.revision as i64;
        if let Some(named) = &mut references.ontology {
            ensure(baseline.ontology_id.as_ref() == Some(&named.id), Code::Conflict)?;
            let model = required::<Ontology>(ctx, &*self.context.store, &named.id).await?.value;
            named.revision = model.revision as i64;
        }
        let ids: Vec<String> = references.decisions.iter().map(|decision| decision.id.clone()).collect();
        let approved = self.ports.approvals.approved_decisions(ctx, project_id, &ids, false).await?;
        for named in &mut references.decisions {
            if let Some(FrozenDecision { id, revision, digest }) =
                approved.iter().find(|decision| decision.id == named.id).cloned()
            {
                *named = WorkflowReferencesDecision { id, revision: revision as i64, digest };
            }
        }
        Ok(())
    }

    /// Approves the bundle's decision candidate as its owner confirmed it, on the project as the activation leaves it: its
    /// basis, adoptions and prerequisites are fixed again and its scope must still stand. The approval is recorded as the
    /// confirming owner's.
    async fn approve_decision(
        &self,
        ctx: &Ctx,
        bundle: &Evolution,
        candidate: &Entry<Decision>,
        combination: &Combination<'_>,
    ) -> Result<()> {
        let context = &*self.context;
        let store = &*context.store;
        let project = combination.next_project;
        let decision = &candidate.value;
        let request = object(&store.require(ctx, Kind::Requests, &decision.request_id).await?)?;
        let mut approvals = bundle.approvals.iter();
        let confirmation = approvals.find(|approval| approval.target_id == decision.id).ok_or(Code::NotReady)?;
        let adoptions = self.adoptions(ctx, bundle, decision).await?;
        let basis = context.basis(ctx, project, Some(&request)).await?;
        let adoptions = decision_adoptions(ctx, store, &bundle.project_id, &adoptions).await?;
        let prerequisites = &decision.prerequisites;
        let approved =
            self.ports.approvals.approved_decisions(ctx, &bundle.project_id, prerequisites, false).await?;
        let record = candidate
            .object()
            .clone()
            .with("basis", basis)
            .with("adoptionPrerequisites", adoptions.iter().map(adoption_prerequisite_object).collect::<Value>())
            .with("status", DecisionStatus::Approved.as_str())
            .with("approvedBy", &confirmation.actor_id)
            .with("approvedPrerequisites", approved.iter().map(frozen_object).collect::<Value>())
            .with("updatedAt", context.now());
        let approved = Entry::<Decision>::read(record.to_json().into())?;
        assert_decision_scope(ctx, context, project, &approved).await?;
        put::<Decision>(ctx, store, record, decision.revision).await?;
        let action = "decision.reviewed_in_evolution";
        store.audit(ctx, &bundle.project_id, &confirmation.actor_id, action, &decision.id, context.now())
    }

    /// What the decision needs adopted, each record this bundle itself adopts at the revision its adoption made.
    async fn adoptions(
        &self,
        ctx: &Ctx,
        bundle: &Evolution,
        decision: &Decision,
    ) -> Result<Vec<AdoptionReference>> {
        use cstore::DecisionAdoptionPrerequisiteKind as Adoptable;
        let mut adoptions = Vec::new();
        for prerequisite in decision.adoption_prerequisites.iter().flatten() {
            let mut adoption = AdoptionReference::from(prerequisite);
            if bundle.targets.iter().any(|target| target.id == prerequisite.id) {
                let kind = match prerequisite.kind {
                    Adoptable::Ontology => Kind::Ontologies,
                    Adoptable::Profile => Kind::Profiles,
                };
                let adopted = object(&self.context.store.require(ctx, kind, &prerequisite.id).await?)?;
                adoption.revision = adopted.number("revision").ok_or(Code::InternalError)?;
            }
            adoptions.push(adoption);
        }
        Ok(adoptions)
    }
}

/// The records a profile or decision candidate names that must be active before it.
fn dependencies(kind: EvolutionTargetKind, record: &Object) -> Vec<&JsStr> {
    let (ids, references) = match kind {
        EvolutionTargetKind::Profile => {
            (&Value::Undefined, record.member("workflow").member("references").member("decisions"))
        }
        _ => (record.member("prerequisites"), record.member("adoptionPrerequisites")),
    };
    let ids = ids.as_array().unwrap_or_default().iter();
    let referenced = references.as_array().unwrap_or_default().iter().map(|reference| reference.member("id"));
    ids.chain(referenced).filter_map(Value::as_js).collect()
}

/// Whether the candidate keeps every registered check and required external CI of the current profile, and its limits.
fn keeps_limits(current: &Entry<Profile>, candidate: &Entry<Profile>) -> bool {
    let checks = |profile: &Entry<Profile>| profile.object().array("checks").unwrap_or_default().to_vec();
    let kept_checks = checks(candidate);
    checks(current).iter().all(|check| kept_checks.contains(check))
        && current.value.required_ci.iter().all(|name| candidate.value.required_ci.contains(name))
        && Value::or_null(current.object().get("limits")) == Value::or_null(candidate.object().get("limits"))
}

/// Whether the repository holds the candidate's instructions: as the prompt template of exactly the `MILO.md` the
/// candidate was made from, or in the `AGENTS.md` that the baseline changed.
fn holds_instructions(snapshot: &RuntimeSnapshot, candidate: &Profile, baseline: &Baseline) -> bool {
    let source = candidate.source.get().filter(|source| source.path == FACTORY_PATH);
    let is_definition = source.is_some_and(|source| {
        snapshot.files.iter().any(|file| file.path == FACTORY_PATH && is_source(file, source))
    });
    let in_agents_file = |file: &RuntimeSnapshotFile| {
        file.path == "AGENTS.md"
            && file.content.as_ref().is_some_and(|content| content.contains(&candidate.harness_instructions))
    };
    is_definition || (!baseline.changes.is_empty() && snapshot.files.iter().any(in_agents_file))
}

/// Whether the file is the definition's: by the provider's digest, or by that of its text, which every provider shares.
fn is_source(file: &RuntimeSnapshotFile, source: &FactorySource) -> bool {
    let digest = source.content_digest.as_ref().filter(|digest| !digest.is_empty());
    let has_text = |digest: &String| definition_text(file).is_some_and(|text| content_digest(&*text) == *digest);
    file.digest == source.digest || digest.is_some_and(has_text)
}

fn frozen_object(decision: &FrozenDecision) -> Object {
    obj! { "id" => &decision.id, "revision" => decision.revision, "digest" => &decision.digest }
}
