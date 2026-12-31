//! Baselines and ontologies, whose adoption and publication are long work.

use base::Result;
use cstore::ControlAction;
use ctx::Ctx;
use httpapp::{Reply, Request, Response};
use profile::OntologyAdoption;
use routes::{Api, Deferral, id, input, project_id};

/// Leaves the work on the target the path names, at the revision of the body, to a control job. The revision is read
/// before the actor.
async fn defer(api: &Api, ctx: &Ctx, request: &Request, action: ControlAction) -> Result<Reply> {
    let revision = Some(input::revision(&request.json_body()?)?);
    let work = Deferral { revision, ..Deferral::new(action, id(request)) };
    Ok(api.defer(ctx, request, work).await?.into())
}

pub(crate) async fn adopt_baseline(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    if api.defers_long_work {
        return defer(api, ctx, request, ControlAction::BaselineAdopt).await;
    }
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let baselines = &api.services.baselines;
    let baseline = baselines.adopt(ctx, &actor.id, project_id(request), id(request), revision).await?;
    Ok(baseline.raw().clone().into())
}

pub(crate) async fn publish_baseline(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    if api.defers_long_work {
        return defer(api, ctx, request, ControlAction::BaselinePublish).await;
    }
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let delivery = &api.services.delivery;
    let pull = delivery.publish_baseline(ctx, &actor, project_id(request), id(request), revision).await?;
    Ok(pull.raw().clone().into())
}

pub(crate) async fn adopt_ontology(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Reply> {
    if api.defers_long_work {
        return defer(api, ctx, request, ControlAction::OntologyAdopt).await;
    }
    let actor = api.actor(ctx, request).await?;
    let revision = input::revision(&request.json_body()?)?;
    let (baselines, adoption) = (&api.services.baselines, OntologyAdoption::Meaning);
    let ontology =
        baselines.adopt_ontology(ctx, &actor.id, project_id(request), id(request), revision, adoption).await?;
    Ok(ontology.raw().clone().into())
}
