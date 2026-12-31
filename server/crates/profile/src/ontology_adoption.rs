//! The adoption of a project's reviewed business models.

use base::Result;
use cstore::{Baseline, Ontology, OntologyChangeKind, OntologyStatus, Project, ProjectStatus, Role};
use ctx::Ctx;
use domain::{Code, ensure};
use records::{Entry, put, required};
use requests::latest_adoption;
use workscope::scope::{business_model_problems, ontology_meaning, same_ontology_evidence, valid_evidence};

use crate::baselines::{Baselines, ensure_independent_adoption};
use crate::repository::Repository;

/// How a business model candidate is activated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OntologyAdoption {
    /// The adoption of its meaning by an owner of that meaning: an administrator or a designated domain expert.
    Meaning,
    /// The renewal of the latest adoption at new file locations, under an administrator's authority.
    Relocation,
}

impl OntologyAdoption {
    fn action(self) -> &'static str {
        match self {
            OntologyAdoption::Meaning => "ontology.adopted",
            OntologyAdoption::Relocation => "ontology.relocation",
        }
    }
}

impl Baselines {
    /// Activates a reviewed business model candidate for its baseline.
    ///
    /// A relocation runs without a new review of the meaning: it renews the project's latest adoption only for a candidate
    /// recorded as a relocation of exactly that adoption, and only while the candidate's baseline still has no model, that
    /// adoption is still the latest one and the meaning and every element's cited bytes are still equal; otherwise it is a
    /// conflict and nothing changes. Requests whose analysis or decisions rest on meaning the activated model states
    /// differently move to confirmation in the same transaction.
    pub async fn adopt_ontology(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        revision: f64,
        adoption: OntologyAdoption,
    ) -> Result<Entry<Ontology>> {
        let context = &*self.context;
        let project = self.owned_project(ctx, actor_id, project_id, adoption).await?;
        ensure(project.ontology_enabled, Code::NotReady)?;
        let ontology = required::<Ontology>(ctx, &*context.store, id).await?.value;
        ensure_independent_adoption(ctx, context, project_id, id).await?;
        ensure(ontology.project_id == project_id, Code::NotFound)?;
        let source = context.current_source(ctx, actor_id, project_id).await?;
        ensure(source.branch_sha == ontology.source_sha, Code::Conflict)?;
        let repository = Repository::open(ctx, context, &project).await?;
        let snapshot = repository.snapshot(ctx, &ontology.source_sha).await?;
        let is_grounded = business_model_problems(&ontology, &snapshot).is_empty()
            && ontology.concepts.iter().all(|concept| valid_evidence(&concept.evidence, &snapshot))
            && ontology.relations.iter().all(|relation| valid_evidence(&relation.evidence, &snapshot));
        ensure(is_grounded, Code::NotReady)?;
        let recorded = context.write(ctx, actor_id, project_id, adoption.action(), id, |ctx| async move {
            let ctx = &ctx;
            let store = &*context.store;
            let project = self.owned_project(ctx, actor_id, project_id, adoption).await?;
            let current = required::<Ontology>(ctx, store, id).await?;
            ensure_independent_adoption(ctx, context, project_id, id).await?;
            let is_reviewed = current.value.revision == revision
                && project.baseline_id.as_ref() == Some(&current.value.baseline_id);
            ensure(is_reviewed, Code::Conflict)?;
            if adoption == OntologyAdoption::Relocation {
                self.ensure_relocation(ctx, project_id, &current.value).await?;
            }
            let is_adoptable =
                current.value.status == OntologyStatus::Candidate && current.value.uncertainties.is_empty();
            ensure(is_adoptable, Code::NotReady)?;
            let takes_models = project.ontology_enabled && project.status != ProjectStatus::Disconnected;
            ensure(takes_models, Code::NotReady)?;
            let adopted = current
                .object()
                .clone()
                .with("status", OntologyStatus::Adopted.as_str())
                .with("adoptedBy", actor_id)
                .with("updatedAt", context.now());
            let adopted = put::<Ontology>(ctx, store, adopted, revision).await?;
            let baseline = required::<Baseline>(ctx, store, &current.value.baseline_id).await?;
            let next = baseline.object().clone().with("ontologyId", id).with("updatedAt", context.now());
            put::<Baseline>(ctx, store, next, baseline.value.revision).await?;
            (self.reconfirm_meaning)(ctx, project_id, actor_id).await?;
            Ok(adopted)
        });
        recorded.await
    }

    /// The project, for an actor who may activate one of its models this way.
    async fn owned_project(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        adoption: OntologyAdoption,
    ) -> Result<Project> {
        match adoption {
            OntologyAdoption::Meaning => self.context.business_model_owner(ctx, actor_id, project_id).await,
            OntologyAdoption::Relocation => self.context.project(ctx, actor_id, project_id, Role::Admin).await,
        }
    }

    /// Refuses renewing anything but the latest adoption (`not_ready` for a candidate that is no recorded relocation), and
    /// only while its baseline has no model and meaning and cited bytes are identical (`conflict` otherwise).
    async fn ensure_relocation(&self, ctx: &Ctx, project_id: &str, current: &Ontology) -> Result<()> {
        let store = &*self.context.store;
        let is_relocation = current.change_kind == Some(OntologyChangeKind::Relocation);
        let previous_id = current.previous_id.get().filter(|_| is_relocation).ok_or(Code::NotReady)?;
        let latest = latest_adoption(ctx, store, project_id).await?;
        let baseline = required::<Baseline>(ctx, store, &current.baseline_id).await?.value;
        let latest = latest.filter(|_| baseline.ontology_id.is_none()).ok_or(Code::Conflict)?.value;
        let is_same = latest.id == *previous_id
            && ontology_meaning(&latest) == ontology_meaning(current)
            && same_ontology_evidence(&latest, current);
        ensure(is_same, Code::Conflict)
    }
}
