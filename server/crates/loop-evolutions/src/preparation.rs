//! How a review's proposals become a bundle.

use std::collections::HashSet;

use base::Result;
use cstore::{
    BusinessScenario, Evolution, EvolutionStatus, EvolutionTargetKind, Profile, Project, Review, ReviewKind,
    ReviewProposal,
};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::{RecordRef, parse_ref, request_basis};
use js::{locale_compare, prefix_utf16, sort_utf16};
use jsjson::{Object, Value, arr, obj};
use loop_records::{owned, workflow_object};
use platform::{StateStore, ensure_active, hash};
use profile::{ensure_candidate_content, ensure_no_extensions, profile_content, validated_workflow};
use profile_candidate::parse_candidate;
use records::input::{positive_integer, strict_object};
use records::{Entry, listed, object, put, required, string_list};
use rules::improvement::scenarios_preserved;
use store::Kind;

use crate::Evolutions;
use crate::analysis_preview::{Preview, analysis_preview};
use crate::evolutions::basis_object;

/// What the name of a profile that a review's workflow makes keeps of the current profile's, in UTF-16 code units.
const REVISED_NAME_KEPT: usize = 185;
const REVISED_NAME_SUFFIX: &str = " · 리뷰 개정";

/// What the preparation of a bundle states.
struct Preparation {
    /// The review's revision.
    revision: f64,
    targets: Vec<RecordRef>,
    proposal_ids: Vec<String>,
    /// The profile candidate the bundle adds, as the profile schema takes it.
    profile: Option<Object>,
    /// The request's analysis as it should be once the bundle is activated.
    analysis: Option<Object>,
}

impl Preparation {
    fn read(input: &Value) -> Result<Preparation> {
        let input = strict_object(input, &["revision", "targets", "proposalIds", "profile", "analysis"])?;
        let revision = positive_integer(input, "revision")?;
        let targets = input.array("targets").ok_or(Code::InvalidInput)?;
        let targets: Option<Vec<RecordRef>> = targets.iter().map(parse_ref).collect();
        let proposals = input.array("proposalIds").filter(|ids| !ids.is_empty()).ok_or(Code::InvalidInput)?;
        let proposal_id = |id: &Value| Some(id.as_js().filter(|id| !id.is_empty())?.well_formed().into_owned());
        let proposal_ids: Option<Vec<String>> = proposals.iter().map(proposal_id).collect();
        let profile = match input.member("profile") {
            Value::Undefined => None,
            candidate => Some(parse_candidate(candidate).map_err(|_| Code::InvalidInput)?),
        };
        let analysis = match input.member("analysis") {
            Value::Undefined => None,
            Value::Object(analysis) => {
                let candidate = obj! { "kind" => "analysis", "analysis" => analysis };
                cruntime::check("candidate", &candidate.into()).map_err(|_| Code::InvalidInput)?;
                Some(analysis.clone())
            }
            _ => return Err(Code::InvalidInput.error()),
        };
        Ok(Preparation {
            revision,
            targets: targets.ok_or(Code::InvalidInput)?,
            proposal_ids: proposal_ids.ok_or(Code::InvalidInput)?,
            profile,
            analysis,
        })
    }

    /// Tells one preparation from another, whatever the order of its targets and proposals.
    fn digest(&self) -> String {
        let mut targets: Vec<&RecordRef> = self.targets.iter().collect();
        targets.sort_by(|a, b| locale_compare(&a.id, &b.id));
        let mut proposal_ids = self.proposal_ids.clone();
        sort_utf16(&mut proposal_ids);
        let mut stated = obj! {
            "revision" => self.revision,
            "targets" => targets.into_iter().map(reference_object).collect::<Value>(),
            "proposalIds" => proposal_ids,
        };
        if let Some(profile) = &self.profile {
            stated.set("profile", profile);
        }
        if let Some(analysis) = &self.analysis {
            stated.set("analysis", analysis);
        }
        hash(stated)
    }
}

fn reference_object(reference: &RecordRef) -> Object {
    obj! {
        "kind" => reference.kind.as_str(),
        "id" => &reference.id,
        "revision" => reference.revision,
    }
}

/// A target of the bundle being prepared.
struct Target {
    kind: EvolutionTargetKind,
    id: String,
    /// As the bundle records it, with the digest of its content.
    record: Object,
}

impl Evolutions {
    /// Prepares the bundle of a request's review, as the owner of the review's work. The input is
    /// `{revision, targets, proposalIds, profile?, analysis?}`.
    ///
    /// The bundle names the review revision's every proposal, each target exactly at its revision (a baseline only the
    /// adopted one, a model only while the project's ontology is on), a profile candidate, given or the one a proposal's
    /// workflow yields, and the request's analysis as it will be once activated. A pending bundle locks its candidates, and
    /// preparing one never changes the active combination. The same preparation of the same review answers the bundle it
    /// already made. An analysis the owner supplies is kept with the project's secrets redacted from its prose, and is
    /// `invalid_input` when one sits in its identifiers, paths, evidence or names.
    ///
    /// The execution-method change of a pattern review has one route only, its improvement batch's pull request, whose
    /// bundle [`prepare_batch`](Self::prepare_batch) makes from the head's definition (`not_ready` here), so that the
    /// repository's `MILO.md` stays the single source of the factory definition.
    pub async fn prepare(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let review = owned::<Review>(ctx, &*self.context.store, project_id, review_id).await?.value;
        ensure(review.kind != ReviewKind::Pattern, Code::NotReady)?;
        self.prepare_bundle(ctx, actor_id, project_id, review_id, input).await
    }

    /// Prepares the bundle of an improvement batch: of its pattern review, with the candidate of the pull request's head.
    /// Another review is `not_found`. Otherwise it is [`prepare`](Self::prepare).
    pub async fn prepare_batch(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let review = owned::<Review>(ctx, &*self.context.store, project_id, review_id).await?.value;
        ensure(review.kind == ReviewKind::Pattern, Code::NotFound)?;
        self.prepare_bundle(ctx, actor_id, project_id, review_id, input).await
    }

    async fn prepare_bundle(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        input: &Value,
    ) -> Result<Entry<Evolution>> {
        let preparation = &Preparation::read(input)?;
        let action = "evolution.proposed";
        let proposed = self.context.write(ctx, actor_id, project_id, action, review_id, |ctx| async move {
            self.propose(&ctx, actor_id, project_id, review_id, preparation).await
        });
        proposed.await
    }

    async fn propose(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        review_id: &str,
        preparation: &Preparation,
    ) -> Result<Entry<Evolution>> {
        let context = &*self.context;
        let store = &*context.store;
        let review = owned::<Review>(ctx, store, project_id, review_id).await?;
        let Entry { value: Review { revision, kind, request_id, .. }, .. } = &review;
        let project = self.ports.review.review_owner(ctx, actor_id, project_id, request_id.as_deref()).await?;
        ensure_active(&project)?;
        let assessment = review.value.assessment.as_ref().filter(|_| *revision == preparation.revision);
        let proposals = &assessment.ok_or(Code::Conflict)?.proposals;

        let preparation_digest = preparation.digest();
        let bundles = listed::<Evolution>(ctx, store, Some(project_id)).await?;
        let mut own_bundles = bundles.iter().filter(|bundle| bundle.value.review_id == review_id);
        if let Some(bundle) =
            own_bundles.clone().find(|bundle| bundle.value.preparation_digest == preparation_digest)
        {
            return Ok(bundle.clone());
        }
        ensure_every_proposal(proposals, &preparation.proposal_ids)?;

        let before = self.current_basis(ctx, project_id).await?;
        let mut targets = Vec::new();
        for reference in &preparation.targets {
            targets.push(named_target(ctx, store, project_id, &project, reference).await?);
        }
        ensure(are_distinct(&targets), Code::InvalidInput)?;
        let entity = context.entity(project_id, self.new_id()?);
        let selected = required::<Profile>(ctx, store, &project.profile_id).await?;
        let names_profile = has_kind(&targets, EvolutionTargetKind::Profile);
        let candidate = match &preparation.profile {
            Some(candidate) => Some(candidate.clone()),
            None if names_profile => None,
            None => revised_workflow(&selected, proposals)?,
        };
        if let Some(candidate) = candidate {
            ensure(!names_profile, Code::InvalidInput)?;
            targets.push(self.add_candidate(ctx, project_id, &entity.id, *kind, &selected, candidate).await?);
        }
        ensure(proposals.iter().all(|proposal| has_kind(&targets, proposal.target)), Code::NotReady)?;
        let is_proposed = |target: &Target| proposals.iter().any(|proposal| proposal.target == target.kind);
        ensure(targets.iter().all(is_proposed), Code::InvalidInput)?;

        let target_records = &targets.iter().map(|target| &target.record).collect::<Value>();
        let is_same = |bundle: &&Entry<Evolution>| {
            bundle.value.status == EvolutionStatus::Proposed
                && bundle.value.review_revision == *revision
                && bundle.object().member("targets") == target_records
        };
        if let Some(bundle) = own_bundles.find(is_same) {
            return Ok(bundle.clone());
        }
        let request = match request_id.as_deref().filter(|id| !id.is_empty()) {
            Some(id) => Some(object(&store.require(ctx, Kind::Requests, id).await?)?),
            None => None,
        };
        let model = targets.iter().find(|target| target.kind == EvolutionTargetKind::Ontology);
        let preview = Preview {
            analysis: request.as_ref().and_then(|request| request.object("analysis")),
            supplied: preparation.analysis.as_ref(),
            model_id: model.map(|target| target.id.as_str()),
        };
        let preview = analysis_preview(ctx, store, project_id, preview).await?;
        if let Some(preview) = &preview {
            let scenarios =
                Value::or_null(preview.member("workScope").as_object().and_then(|scope| scope.get("scenarios")));
            let scenarios: Option<Vec<BusinessScenario>> = jsjson::from_value(scenarios)?;
            let kept = scenarios_preserved(&review.value.evidence.scenarios, &scenarios.unwrap_or_default());
            ensure(kept, Code::NotReady)?;
        }
        ensure(!targets.iter().any(|target| is_locked(&bundles, target)), Code::Conflict)?;

        let record = entity
            .object()
            .with("preparationDigest", preparation_digest)
            .with("requestBasis", Value::or_null(request.as_ref().map(request_basis)))
            .with("analysisPreview", Value::or_null(preview))
            .with("reviewId", review_id)
            .with("reviewRevision", *revision)
            .with("requestId", Value::or_null(request_id.as_ref()))
            .with("evidenceDigest", &review.value.evidence_digest)
            .with("before", basis_object(&before))
            .with("targets", target_records)
            .with("proposalIds", preparation.proposal_ids.as_slice())
            .with("scenarios", review.object().member("evidence").member("scenarios"))
            .with("status", EvolutionStatus::Proposed.as_str())
            .with("approvals", arr![])
            .with("adoptedAt", Value::Null)
            .with("adoptedBy", Value::Null)
            .with("activation", Value::Null)
            .with("reflections", arr![])
            .with("humanRework", arr![]);
        put::<Evolution>(ctx, store, record, 0.0).await
    }

    /// Stores the profile candidate of the bundle, which nothing validated yet.
    ///
    /// Outside a pattern review a profile change is only the workflow step that a meaning change requires: the harness
    /// instructions, checks, external CI and limits stay those of the current profile (`invalid_input`).
    async fn add_candidate(
        &self,
        ctx: &Ctx,
        project_id: &str,
        evolution_id: &str,
        review: ReviewKind,
        selected: &Entry<Profile>,
        candidate: Object,
    ) -> Result<Target> {
        ensure_no_extensions(&string_list(candidate.member("extensions")))?;
        let changes_workflow_only = ["harnessInstructions", "checks", "requiredCi", "limits"]
            .iter()
            .all(|member| Value::or_null(candidate.get(member)) == Value::or_null(selected.object().get(member)));
        ensure(review == ReviewKind::Pattern || changes_workflow_only, Code::InvalidInput)?;
        let workflow = validated_workflow(&candidate)?;
        ensure_candidate_content(ctx, &self.context, project_id, &candidate).await?;
        let mut record = self.context.entity(project_id, self.new_id()?).object();
        record.extend(candidate);
        let record = record
            .with("workflow", workflow_object(&workflow))
            .with("evolutionId", evolution_id)
            .with("validated", false)
            .with("compatible", false);
        let stored = put::<Profile>(ctx, &*self.context.store, record, 0.0).await?;
        let kind = EvolutionTargetKind::Profile;
        let reference = RecordRef { kind, id: stored.value.id.clone(), revision: stored.value.revision };
        let record = reference_object(&reference).with("digest", hash(stored.object()));
        Ok(Target { kind, id: reference.id, record })
    }
}

/// All the meaning changes a review proposes form one confirmation unit: a bundle names each of its proposals once.
fn ensure_every_proposal(proposals: &[ReviewProposal], named: &[String]) -> Result<()> {
    let distinct: HashSet<&String> = named.iter().collect();
    let is_known = |id: &String| proposals.iter().any(|proposal| proposal.id == *id);
    ensure(distinct.len() == named.len() && named.iter().all(is_known), Code::InvalidInput)?;
    ensure(proposals.iter().all(|proposal| distinct.contains(&proposal.id)), Code::NotReady)
}

/// The record a preparation names, exactly at its revision.
async fn named_target(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    project: &Project,
    reference: &RecordRef,
) -> Result<Target> {
    let RecordRef { kind, id, revision } = reference;
    let candidate = object(&store.require(ctx, kind_of(*kind), id).await?)?;
    ensure(candidate.string("projectId").is_some_and(|owner| *owner == *project_id), Code::NotFound)?;
    ensure(candidate.number("revision") == Some(*revision), Code::Conflict)?;
    let is_ready = match kind {
        EvolutionTargetKind::Baseline => {
            project.baseline_id.as_ref() == Some(id)
                && candidate.string("status").is_some_and(|status| *status == *"adopted")
                && candidate.truthy("adoptedBy")
        }
        EvolutionTargetKind::Ontology => project.ontology_enabled,
        EvolutionTargetKind::Profile | EvolutionTargetKind::Decision => true,
    };
    ensure(is_ready, Code::NotReady)?;
    let record = reference_object(reference).with("digest", hash(candidate));
    Ok(Target { kind: *kind, id: id.clone(), record })
}

fn kind_of(target: EvolutionTargetKind) -> Kind {
    match target {
        EvolutionTargetKind::Baseline => Kind::Baselines,
        EvolutionTargetKind::Ontology => Kind::Ontologies,
        EvolutionTargetKind::Profile => Kind::Profiles,
        EvolutionTargetKind::Decision => Kind::Decisions,
    }
}

fn has_kind(targets: &[Target], kind: EvolutionTargetKind) -> bool {
    targets.iter().any(|target| target.kind == kind)
}

/// Whether no record is named twice and at most one baseline, one model and one profile is named.
fn are_distinct(targets: &[Target]) -> bool {
    let ids: HashSet<&String> = targets.iter().map(|target| &target.id).collect();
    let single = [EvolutionTargetKind::Baseline, EvolutionTargetKind::Ontology, EvolutionTargetKind::Profile];
    let count = |kind| targets.iter().filter(|target| target.kind == kind).count();
    ids.len() == targets.len() && single.into_iter().all(|kind| count(kind) <= 1)
}

/// The current profile with the workflow a proposal states; None when no profile proposal states one.
fn revised_workflow(selected: &Entry<Profile>, proposals: &[ReviewProposal]) -> Result<Option<Object>> {
    let workflow = proposals
        .iter()
        .filter(|proposal| proposal.target == EvolutionTargetKind::Profile)
        .find_map(|proposal| proposal.workflow_json.as_deref().filter(|workflow| !workflow.is_empty()));
    let Some(workflow) = workflow else { return Ok(None) };
    let workflow = jsjson::parse(workflow).map_err(|_| Code::InvalidInput)?;
    let mut name = prefix_utf16(&selected.value.name, REVISED_NAME_KEPT);
    name.push_str(REVISED_NAME_SUFFIX);
    let revised = profile_content(selected.object())
        .with("name", name)
        .with("parentId", &selected.value.id)
        .with("workflow", workflow);
    Ok(Some(parse_candidate(&revised.into()).map_err(|_| Code::InvalidInput)?))
}

/// Whether a pending bundle already names the target.
fn is_locked(bundles: &[Entry<Evolution>], target: &Target) -> bool {
    let pending = bundles.iter().filter(|bundle| bundle.value.status == EvolutionStatus::Proposed);
    pending.flat_map(|bundle| &bundle.value.targets).any(|locked| locked.id == target.id)
}
