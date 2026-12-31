//! What a tier judgment is made from besides the pull request itself: the project's active rubric, its adopted business
//! model, and the fingerprints of the state both were read in.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{
    Baseline, Importance, Ontology, OntologyConcept, Policy, PolicyStatus, Profile, Project, RemotePull,
    SourceVerdict,
};
use ctx::Ctx;
use jsjson::{Object, Value, obj};
use landing::PullReviewInputs;
use platform::{Context, hash};
use records::{listed, required};
use requests::model_reevaluation;
use workscope::scope::unresolved_business_contracts;

use crate::written::or_null;

/// The project's active rubric revision, its values as the policy stores them.
#[derive(Clone, Debug)]
pub(crate) struct ActiveRubric {
    pub id: String,
    pub revision: f64,
    pub rubric: Value,
    /// The review the rubric was validated with; null for none.
    pub validated_review: Value,
}

impl ActiveRubric {
    pub(crate) fn object(&self) -> Object {
        obj! {
            "id" => &self.id,
            "revision" => self.revision,
            "rubric" => &self.rubric,
            "validatedReview" => &self.validated_review,
        }
    }

    pub(crate) fn value(&self) -> Result<cstore::ActiveRubric> {
        Ok(jsjson::from_value(self.object().into())?)
    }
}

/// The adopted model for a pull request's target.
#[derive(Clone, Debug, Default)]
pub(crate) struct OntologyState {
    /// The adopted ontology; None while none is adopted.
    pub ontology: Option<Ontology>,
    /// What the review is given of the ontology, while the model confirms every element the change touches.
    pub input: Option<Object>,
    /// Whether a pending re-evaluation or an unconfirmed touched concept leaves the model's meaning unconfirmed.
    pub is_unconfirmed: bool,
}

impl OntologyState {
    /// Whether the model confirms every touched element.
    pub(crate) fn is_ready(&self) -> bool {
        self.input.is_some()
    }
}

/// Reads the inputs of a project's judgments; the reviews of its pull requests read theirs here too.
pub(crate) struct ReviewInputs {
    pub context: Arc<Context>,
}

#[async_trait]
impl PullReviewInputs for ReviewInputs {
    async fn active_rubric(&self, ctx: &Ctx, project_id: &str) -> Result<Value> {
        let active = self.rubric(ctx, project_id).await?;
        Ok(active.map_or(Value::Null, |active| active.rubric))
    }

    async fn ontology(&self, ctx: &Ctx, project: &Project, remote: &RemotePull) -> Result<Value> {
        let state = self.ontology_state(ctx, project, remote).await?;
        Ok(Value::or_null(state.input))
    }
}

impl ReviewInputs {
    /// The project's active rubric revision. A paused or archived one, or one without a rubric, is none.
    pub(crate) async fn rubric(&self, ctx: &Ctx, project_id: &str) -> Result<Option<ActiveRubric>> {
        let policies = listed::<Policy>(ctx, &*self.context.store, Some(project_id)).await?;
        let active = policies
            .iter()
            .filter(|policy| policy.value.status == PolicyStatus::Active && policy.value.rubric.is_some())
            .map(|policy| ActiveRubric {
                id: policy.value.id.clone(),
                revision: policy.value.revision,
                rubric: policy.object().member("rubric").clone(),
                validated_review: or_null(policy.object().member("validatedReview")),
            })
            .next();
        Ok(active)
    }

    /// The project's adopted ontology; None while its ontology is off or none is adopted.
    pub(crate) async fn adopted_model(&self, ctx: &Ctx, project: &Project) -> Result<Option<Ontology>> {
        let model = self.context.current_model(ctx, project).await?;
        adopted(model.ontology.as_ref())
    }

    /// The adopted model for the pull request's target, and whether it confirms every touched element.
    pub(crate) async fn ontology_state(
        &self,
        ctx: &Ctx,
        project: &Project,
        remote: &RemotePull,
    ) -> Result<OntologyState> {
        let model = self.context.current_model(ctx, project).await?;
        let adopted = adopted(model.ontology.as_ref())?;
        let is_reevaluated = match model.baseline {
            Some(baseline) => self.is_reevaluated(ctx, project, baseline).await?,
            None => false,
        };
        let Some(ontology) = adopted else {
            let is_unconfirmed = project.ontology_enabled && is_reevaluated;
            return Ok(OntologyState { is_unconfirmed, ..OntologyState::default() });
        };
        let relevant = touched_concepts(&ontology, remote);
        let is_unconfirmed =
            project.ontology_enabled && (is_reevaluated || relevant.iter().any(|concept| is_unsure(concept)));
        let contexts: Vec<String> = relevant
            .iter()
            .filter_map(|concept| concept.context_id.clone())
            .filter(|context| !context.is_empty())
            .collect();
        let is_resolved = ontology
            .business_model
            .as_ref()
            .is_some_and(|model| unresolved_business_contracts(model, &contexts).is_empty());
        let is_ready =
            is_resolved && ontology.source_sha == remote.base_sha && !relevant.is_empty() && !is_unconfirmed;
        let stored = model.ontology.unwrap_or_default();
        let input =
            ["concepts", "relations", "turtle", "businessModel"].map(|name| (name, stored.member(name).clone()));
        Ok(OntologyState {
            input: is_ready.then(|| input.into_iter().collect()),
            ontology: Some(ontology),
            is_unconfirmed,
        })
    }

    /// Whether the project's model has to be evaluated again for the baseline's source.
    async fn is_reevaluated(&self, ctx: &Ctx, project: &Project, baseline: Object) -> Result<bool> {
        let baseline: Baseline = jsjson::from_value(baseline.into())?;
        let sha = baseline.adopted_sha.as_deref().unwrap_or(&baseline.source_sha);
        let reevaluation = model_reevaluation(ctx, &*self.context.store, project, &baseline, sha).await?;
        Ok(reevaluation.is_some())
    }

    /// The digest of everything a tier judgment depends on besides a human floor and the processing mode: the pull
    /// request's remote state as stored, the project and its authority epoch, the profile revision, the baseline, the
    /// ontology and whether it is on, and the active rubric revision.
    pub(crate) async fn fingerprint(&self, ctx: &Ctx, project_id: &str, remote: &Object) -> Result<String> {
        let store = &*self.context.store;
        let stored = required::<Project>(ctx, store, project_id).await?;
        let model = self.context.current_model(ctx, &stored.value).await?;
        let profile = required::<Profile>(ctx, store, &stored.value.profile_id).await?.value;
        let rubric = self.rubric(ctx, project_id).await?;
        let project = stored.object();
        let baseline = model.baseline.map(|baseline| {
            obj! {
                "id" => baseline.member("id"),
                "revision" => baseline.member("revision"),
                "status" => baseline.member("status"),
                "sha" => baseline.member("adoptedSha"),
                "ontologyId" => baseline.member("ontologyId"),
            }
        });
        let ontology = model.ontology.map(|ontology| {
            obj! {
                "id" => ontology.member("id"),
                "revision" => ontology.member("revision"),
                "status" => ontology.member("status"),
            }
        });
        let rubric = rubric.map(|rubric| obj! { "id" => rubric.id, "revision" => rubric.revision });
        Ok(hash(obj! {
            "head" => remote.member("headSha"),
            "base" => remote.member("baseSha"),
            "branch" => remote.member("baseBranch"),
            "draft" => remote.member("draft"),
            "state" => remote.member("state"),
            "files" => ordered_files(remote.member("files")),
            "complete" => remote.member("complete"),
            "project" => project.member("id"),
            "epoch" => project.member("authorityEpoch"),
            "profile" => obj! { "id" => profile.id, "revision" => profile.revision },
            "baseline" => Value::or_null(baseline),
            "ontology" => Value::or_null(ontology),
            "ontologyEnabled" => project.member("ontologyEnabled"),
            "rubric" => Value::or_null(rubric),
        }))
    }
}

/// The digest of what a re-check of the pull request depends on: its head and base and the project's profile.
pub(crate) fn check_fingerprint(project: &Project, remote: &RemotePull) -> String {
    hash(obj! { "head" => &remote.head_sha, "base" => &remote.base_sha, "profile" => &project.profile_id })
}

/// The ontology, when it is an adopted one.
fn adopted(ontology: Option<&Object>) -> Result<Option<Ontology>> {
    let adopted = ontology.filter(|ontology| ontology.text("status") == "adopted");
    Ok(adopted.map(|ontology| jsjson::from_value(ontology.into())).transpose()?)
}

/// The concepts whose evidence a changed file cites, with every concept related to one, directly or through others.
fn touched_concepts<'a>(ontology: &'a Ontology, remote: &RemotePull) -> Vec<&'a OntologyConcept> {
    let changed: HashSet<&str> = remote.files.iter().map(|file| file.path.as_str()).collect();
    let is_cited =
        |concept: &&OntologyConcept| concept.evidence.iter().any(|item| changed.contains(item.path.as_str()));
    let mut touched: HashSet<&str> =
        ontology.concepts.iter().filter(is_cited).map(|concept| concept.id.as_str()).collect();
    loop {
        let before = touched.len();
        for relation in &ontology.relations {
            let ends = [relation.from.as_str(), relation.to.as_str()];
            if ends.iter().any(|end| touched.contains(end)) {
                touched.extend(ends);
            }
        }
        if touched.len() == before {
            break;
        }
    }
    ontology.concepts.iter().filter(|concept| touched.contains(concept.id.as_str())).collect()
}

fn is_unsure(concept: &OntologyConcept) -> bool {
    concept.importance == Importance::Unknown
        || matches!(concept.source_verdict, SourceVerdict::Conflicting | SourceVerdict::Unconfirmed)
}

/// The members of a changed file in the order the source connectors build them.
const FILE_MEMBERS: [&str; 6] = ["path", "previousPath", "additions", "deletions", "patch", "kind"];

/// The remote's files with the members of each in one order, whatever order they are stored in, so the fingerprint does
/// not depend on who stored the pull request. A member not named here follows in its stored order.
fn ordered_files(files: &Value) -> Value {
    let Some(files) = files.as_array() else { return files.clone() };
    let ordered = files.iter().map(|file| match file.as_object() {
        Some(file) => ordered_file(file).into(),
        None => file.clone(),
    });
    ordered.collect::<Vec<Value>>().into()
}

fn ordered_file(file: &Object) -> Object {
    let mut ordered = Object::new();
    for name in FILE_MEMBERS {
        if let Some(value) = file.get(name) {
            ordered.set(name, value);
        }
    }
    for (name, value) in file.iter() {
        if !ordered.has(name) {
            ordered.set(name, value);
        }
    }
    ordered
}
