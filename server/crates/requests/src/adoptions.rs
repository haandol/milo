//! The business models and profiles a decision's work needs adopted.

use std::collections::HashSet;

use base::Result;
use cstore::{
    Baseline, Decision, DecisionAdoptionPrerequisite, DecisionAdoptionPrerequisiteKind, Ontology, OntologyStatus,
    Profile, Project,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, obj};
use platform::{StateStore, hash};
use records::{Entry, stored};
use serde::Deserialize;

use crate::business_model::is_adopted_by_owner;

/// A decision's reference to a business model or profile its work needs adopted, before the controller fingerprints it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AdoptionReference {
    pub kind: DecisionAdoptionPrerequisiteKind,
    pub id: String,
    pub revision: f64,
    pub impact: String,
}

impl From<&DecisionAdoptionPrerequisite> for AdoptionReference {
    fn from(prerequisite: &DecisionAdoptionPrerequisite) -> AdoptionReference {
        AdoptionReference {
            kind: prerequisite.kind,
            id: prerequisite.id.clone(),
            revision: prerequisite.revision,
            impact: prerequisite.impact.clone(),
        }
    }
}

/// An adoption prerequisite as a decision records it.
pub fn adoption_prerequisite_object(prerequisite: &DecisionAdoptionPrerequisite) -> Object {
    obj! {
        "kind" => prerequisite.kind.as_str(),
        "id" => &prerequisite.id,
        "revision" => prerequisite.revision,
        "impact" => &prerequisite.impact,
        "digest" => &prerequisite.digest,
    }
}

/// The business model or profile a reference names, as stored.
enum Adoptable {
    Ontology(Entry<Ontology>),
    Profile(Entry<Profile>),
}

impl Adoptable {
    async fn stored(
        ctx: &Ctx,
        store: &dyn StateStore,
        kind: DecisionAdoptionPrerequisiteKind,
        id: &str,
    ) -> Result<Option<Adoptable>> {
        Ok(match kind {
            DecisionAdoptionPrerequisiteKind::Ontology => stored(ctx, store, id).await?.map(Adoptable::Ontology),
            DecisionAdoptionPrerequisiteKind::Profile => stored(ctx, store, id).await?.map(Adoptable::Profile),
        })
    }

    /// The record of the project with the id; any other is `not_found`.
    async fn of_project(
        ctx: &Ctx,
        store: &dyn StateStore,
        kind: DecisionAdoptionPrerequisiteKind,
        id: &str,
        project_id: &str,
    ) -> Result<Adoptable> {
        let record = Adoptable::stored(ctx, store, kind, id).await?;
        Ok(record.filter(|record| record.project_id() == project_id).ok_or(Code::NotFound)?)
    }

    fn project_id(&self) -> &str {
        match self {
            Adoptable::Ontology(ontology) => &ontology.value.project_id,
            Adoptable::Profile(profile) => &profile.value.project_id,
        }
    }

    fn revision(&self) -> f64 {
        match self {
            Adoptable::Ontology(ontology) => ontology.value.revision,
            Adoptable::Profile(profile) => profile.value.revision,
        }
    }

    fn is_adopted_model(&self) -> bool {
        match self {
            Adoptable::Ontology(ontology) => {
                ontology.value.status == OntologyStatus::Adopted && ontology.value.adopted_by.is_some()
            }
            Adoptable::Profile(_) => false,
        }
    }

    /// The fingerprint of the reviewed content: the record without its revision and update time and, for a business
    /// model, without its status and adopter, which adoption changes.
    fn digest(&self) -> String {
        let mut content = match self {
            Adoptable::Ontology(ontology) => ontology.object().clone(),
            Adoptable::Profile(profile) => profile.object().clone(),
        };
        content.delete("revision");
        content.delete("updatedAt");
        if content.delete("status").is_some() {
            content.delete("adoptedBy");
        }
        hash(content)
    }
}

/// Fingerprints a decision's adoption references in their order, each naming a business model or profile of the project
/// (`not_found`) at its current revision (`conflict`); a reference named twice is `invalid_input`.
pub async fn decision_adoptions(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    references: &[AdoptionReference],
) -> Result<Vec<DecisionAdoptionPrerequisite>> {
    let named: HashSet<_> = references.iter().map(|reference| (reference.kind, &reference.id)).collect();
    ensure(named.len() == references.len(), Code::InvalidInput)?;
    let mut fingerprinted = Vec::with_capacity(references.len());
    for AdoptionReference { kind, id, revision, impact } in references {
        let record = Adoptable::of_project(ctx, store, *kind, id, project_id).await?;
        ensure(record.revision() == *revision, Code::Conflict)?;
        fingerprinted.push(DecisionAdoptionPrerequisite {
            digest: record.digest(),
            id: id.clone(),
            impact: impact.clone(),
            kind: *kind,
            revision: *revision,
        });
    }
    Ok(fingerprinted)
}

/// Refuses a prerequisite whose record is no longer what the decision was reviewed with: it belongs to the project
/// (`not_found`) and still has the reviewed content at the referenced revision, or the next one when that adopted it
/// (`conflict`).
pub(crate) async fn assert_adoption_unchanged(
    ctx: &Ctx,
    store: &dyn StateStore,
    project_id: &str,
    prerequisite: &DecisionAdoptionPrerequisite,
) -> Result<()> {
    let DecisionAdoptionPrerequisite { kind, id, digest, revision, .. } = prerequisite;
    let record = Adoptable::of_project(ctx, store, *kind, id, project_id).await?;
    let is_reviewed =
        record.revision() == *revision || (record.is_adopted_model() && record.revision() == revision + 1.0);
    ensure(record.digest() == *digest && is_reviewed, Code::Conflict)
}

/// Whether every record a decision's work needs adopted is adopted as it was reviewed, apart from confirming the
/// decision itself: a business model that is the project's enabled model of its current baseline, adopted by an
/// administrator or designated domain expert on that baseline's version at the referenced revision or the one its
/// adoption made; a profile that is the project's active, validated and compatible profile at the referenced revision.
/// A decision that records no adoption prerequisites, not even an empty list, is not ready.
pub async fn decision_adoptions_ready(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: &Project,
    decision: &Decision,
) -> Result<bool> {
    let Some(prerequisites) = &decision.adoption_prerequisites else { return Ok(false) };
    for prerequisite in prerequisites {
        let record = Adoptable::stored(ctx, store, prerequisite.kind, &prerequisite.id).await?;
        let record =
            record.filter(|record| record.project_id() == project.id && record.digest() == prerequisite.digest);
        let is_ready = match record {
            Some(Adoptable::Ontology(ontology)) => {
                is_current_model(&ontology.value, prerequisite.revision, project)
                    && is_model_of_baseline(ctx, store, &ontology.value, project).await?
            }
            Some(Adoptable::Profile(profile)) => {
                project.profile_id == profile.value.id
                    && profile.value.revision == prerequisite.revision
                    && profile.value.validated
                    && profile.value.compatible
            }
            None => false,
        };
        if !is_ready {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_current_model(ontology: &Ontology, reviewed_revision: f64, project: &Project) -> bool {
    project.ontology_enabled
        && is_adopted_by_owner(ontology)
        && (ontology.revision == reviewed_revision || ontology.revision == reviewed_revision + 1.0)
}

/// Whether the project's current baseline names the model, which was made for the version that baseline adopted.
async fn is_model_of_baseline(
    ctx: &Ctx,
    store: &dyn StateStore,
    ontology: &Ontology,
    project: &Project,
) -> Result<bool> {
    let Some(baseline_id) = &project.baseline_id else { return Ok(false) };
    let baseline = stored::<Baseline>(ctx, store, baseline_id).await?.map(|baseline| baseline.value);
    Ok(baseline.is_some_and(|baseline| {
        baseline.ontology_id.as_ref() == Some(&ontology.id)
            && ontology.baseline_id == baseline.id
            && baseline.adopted_sha.as_ref() == Some(&ontology.source_sha)
    }))
}
