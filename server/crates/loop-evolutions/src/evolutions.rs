//! The bundles of the evolution, what they are prepared on and who decides them.

use std::sync::Arc;

use base::Result;
use cstore::{
    Decision, Evolution, EvolutionBefore, EvolutionTarget, EvolutionTargetKind, Project, Role, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ensure};
use factory_loop_domain::request_basis;
use jsjson::{Object, Value, obj};
use loop_records::improvement_batch_of;
use platform::{Context, hash};
use records::{object, required};
use store::Kind;

use crate::EvolutionPorts;

/// The session, workflow and pattern reviews and the evolutions, or bundles, they propose. Running a review, the owners'
/// exact confirmations and the compatible adoption are separate durable actions.
pub struct Evolutions {
    pub(crate) context: Arc<Context>,
    pub(crate) ports: EvolutionPorts,
}

impl Evolutions {
    pub fn new(context: Arc<Context>, ports: EvolutionPorts) -> Evolutions {
        Evolutions { context, ports }
    }

    /// A fresh UUID of a record or claim that the evolutions or the improvement batches create.
    pub fn new_id(&self) -> Result<String> {
        (self.ports.new_id)()
    }

    /// The combination the project's bundles are prepared on now: its baseline with the adopted version, its business model
    /// and its profile, with one digest of all of them and the ontology setting.
    pub(crate) async fn current_basis(&self, ctx: &Ctx, project_id: &str) -> Result<EvolutionBefore> {
        let store = &*self.context.store;
        let project = required::<Project>(ctx, store, project_id).await?.value;
        let model = self.context.current_model(ctx, &project).await?;
        let profile = object(&store.require(ctx, Kind::Profiles, &project.profile_id).await?)?;
        let digest = hash(obj! {
            "baseline" => Value::or_null(model.baseline.as_ref()),
            "ontology" => Value::or_null(model.ontology.as_ref()),
            "profile" => &profile,
            "ontologyEnabled" => project.ontology_enabled,
        });
        Ok(EvolutionBefore {
            source_sha: model.baseline.as_ref().map(|baseline| baseline.text("adoptedSha")).unwrap_or_default(),
            baseline_id: model.baseline.map(|baseline| baseline.text("id")),
            ontology_id: model.ontology.map(|ontology| ontology.text("id")),
            profile_id: profile.text("id"),
            digest,
        })
    }

    /// Refuses a bundle, in the transaction that confirms or adopts it, once what it was prepared from changed: its basis or
    /// the content of its request (`conflict`).
    pub(crate) async fn ensure_basis_holds(&self, ctx: &Ctx, bundle: &Evolution) -> Result<()> {
        ensure(self.basis_holds(ctx, bundle).await?, Code::Conflict)?;
        let Some(request_id) = request_of(bundle) else { return Ok(()) };
        let request = object(&self.context.store.require(ctx, Kind::Requests, request_id).await?)?;
        ensure(bundle.request_basis == Some(request_basis(&request)), Code::Conflict)
    }

    /// Whether the combination the bundle was prepared on is still the project's.
    ///
    /// An improvement batch changes only the execution definition and is compared on its cases' own sources, so a baseline
    /// that its own merge moved does not affect it: only its profile and business model must be the ones it was prepared on.
    async fn basis_holds(&self, ctx: &Ctx, bundle: &Evolution) -> Result<bool> {
        let basis = self.current_basis(ctx, &bundle.project_id).await?;
        let batch = improvement_batch_of(ctx, &*self.context.store, &bundle.project_id, &bundle.id).await?;
        let EvolutionBefore { profile_id, ontology_id, digest, .. } = &bundle.before;
        Ok(match batch {
            Some(_) => *profile_id == basis.profile_id && *ontology_id == basis.ontology_id,
            None => *digest == basis.digest,
        })
    }

    /// Refuses a bundle whose request is cancelled (`cancelled`).
    pub(crate) async fn ensure_request_open(&self, ctx: &Ctx, bundle: &Evolution) -> Result<()> {
        let Some(request_id) = request_of(bundle) else { return Ok(()) };
        let request = required::<WorkRequest>(ctx, &*self.context.store, request_id).await?.value;
        ensure(request.state != WorkRequestState::Cancelled, Code::Cancelled)
    }

    /// The project of a target the actor may confirm: who owns the request's work confirms a decision, an owner of the
    /// business model a model, and an administrator anything else.
    pub(crate) async fn target_owner(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        bundle: &Evolution,
        target: &EvolutionTarget,
    ) -> Result<Project> {
        let context = &*self.context;
        match target.kind {
            EvolutionTargetKind::Decision => {
                let decision = required::<Decision>(ctx, &*context.store, &target.id).await?.value;
                let request = required::<WorkRequest>(ctx, &*context.store, &decision.request_id).await?.value;
                context.own_request(ctx, actor_id, &request).await
            }
            EvolutionTargetKind::Ontology => context.business_model_owner(ctx, actor_id, &bundle.project_id).await,
            EvolutionTargetKind::Baseline | EvolutionTargetKind::Profile => {
                context.project(ctx, actor_id, &bundle.project_id, Role::Admin).await
            }
        }
    }

    /// The project of a bundle the actor may activate: an owner of the business model activates one limited to business
    /// meaning and request decisions, an administrator any other.
    pub(crate) async fn activator(&self, ctx: &Ctx, actor_id: &str, bundle: &Evolution) -> Result<Project> {
        let is_meaning = |target: &EvolutionTarget| {
            matches!(target.kind, EvolutionTargetKind::Ontology | EvolutionTargetKind::Decision)
        };
        if bundle.targets.iter().all(is_meaning) {
            self.context.business_model_owner(ctx, actor_id, &bundle.project_id).await
        } else {
            self.context.project(ctx, actor_id, &bundle.project_id, Role::Admin).await
        }
    }

    /// The project of a bundle whose review work the actor owns.
    pub(crate) async fn review_owner(&self, ctx: &Ctx, actor_id: &str, bundle: &Evolution) -> Result<Project> {
        let request_id = bundle.request_id.as_deref();
        self.ports.review.review_owner(ctx, actor_id, &bundle.project_id, request_id).await
    }
}

/// The request the bundle changes; None for a bundle of the project's own.
pub(crate) fn request_of(bundle: &Evolution) -> Option<&str> {
    bundle.request_id.as_deref().filter(|id| !id.is_empty())
}

/// The bundle's one target of the kind; a bundle may have several decisions only.
pub(crate) fn target_of(bundle: &Evolution, kind: EvolutionTargetKind) -> Option<&EvolutionTarget> {
    bundle.targets.iter().find(|target| target.kind == kind)
}

/// The basis as a bundle records it.
pub(crate) fn basis_object(basis: &EvolutionBefore) -> Object {
    obj! {
        "baselineId" => Value::or_null(basis.baseline_id.as_ref()),
        "ontologyId" => Value::or_null(basis.ontology_id.as_ref()),
        "profileId" => &basis.profile_id,
        "sourceSha" => &basis.source_sha,
        "digest" => &basis.digest,
    }
}
