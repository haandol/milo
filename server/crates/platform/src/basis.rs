//! The fingerprint of the project understanding that runs and decisions rest on.

use base::Result;
use cstore::{Project, Run};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, obj};
use store::Kind;

use crate::state_store::stored_object;
use crate::{Context, hash};

/// The project's adopted understanding, each part as stored; None when there is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub baseline: Option<Object>,
    /// The baseline's ontology, while the project's ontology is on.
    pub ontology: Option<Object>,
}

impl Context {
    /// The project's current baseline and, while its ontology is on, that baseline's ontology.
    pub async fn current_model(&self, ctx: &Ctx, project: &Project) -> Result<Model> {
        let baseline = match project.baseline_id.as_deref() {
            None | Some("") => None,
            Some(id) => stored_object(ctx, &*self.store, Kind::Baselines, id).await?,
        };
        let ontology_id = baseline.as_ref().map(|baseline| baseline.text("ontologyId")).unwrap_or_default();
        let ontology = if project.ontology_enabled && !ontology_id.is_empty() {
            stored_object(ctx, &*self.store, Kind::Ontologies, &ontology_id).await?
        } else {
            None
        };
        Ok(Model { baseline, ontology })
    }

    /// The fingerprint of the project understanding a run or decision relies on: the current baseline and its version,
    /// the ontology setting and, for a request (as stored, None for none), its text and its analysed scope with the
    /// adopted model's contexts, rules, steps, handoffs, terms and relations relevant to that scope, or the whole model
    /// reference when the scope cannot be resolved.
    ///
    /// Runs and decisions store it. When the current value differs, queued work is not admitted, and a decision approved
    /// on the earlier value can no longer be reviewed or used for code work until it is regenerated from a fresh
    /// analysis. So the digest of unchanged records never changes: the order of these members and which of them are
    /// left out, not null, are part of it.
    pub async fn basis(&self, ctx: &Ctx, project: &Project, request: Option<&Object>) -> Result<String> {
        let model = self.current_model(ctx, project).await?;
        let ontology = model.ontology.as_ref();
        let relevant = match request {
            Some(request) => self.decision_basis.as_ref().ok_or(Code::NotReady)?(request, ontology),
            None => None,
        };
        let relevant = relevant.filter(Value::truthy);
        let of_baseline = |key| model.baseline.as_ref().map_or(&Value::Undefined, |baseline| baseline.member(key));

        // Incomplete scope cannot borrow an earlier semantic equality proof.
        let unverified = request.filter(|request| relevant.is_none() && request.truthy("analysis"));
        let unverified = unverified.map(
            |request| obj! { "analysis" => request.member("analysis"), "ontology" => Value::or_null(ontology) },
        );
        let understood = match relevant {
            Some(relevant) => obj! { "enabled" => project.ontology_enabled, "relevant" => relevant }.into(),
            None if project.ontology_enabled => of_baseline("ontologyId").clone(),
            None => Value::Null,
        };
        let requested = request.map(|request| {
            obj! {
                "id" => request.member("id"),
                "title" => request.member("title"),
                "body" => request.member("body"),
                "source" => request.member("source"),
            }
        });
        Ok(hash(obj! {
            "project" => &project.id,
            "baseline" => of_baseline("id"),
            "sha" => of_baseline("adoptedSha"),
            "ontology" => understood,
            "unverifiedAnalysis" => Value::or_null(unverified),
            "request" => Value::or_null(requested),
        }))
    }

    /// The current basis for a run: the project's, with the run's request when it has one.
    pub async fn run_basis(&self, ctx: &Ctx, project: &Project, run: &Run) -> Result<String> {
        let request = match run.request_id.as_deref() {
            None | Some("") => None,
            Some(id) => {
                let request = self.store.require(ctx, Kind::Requests, id).await?;
                Some(request.object().ok_or(Code::InternalError)?)
            }
        };
        self.basis(ctx, project, request.as_ref()).await
    }
}
