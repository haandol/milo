//! Requests, the decisions made for them, and feedback.

use base::Result;
use ctx::Ctx;
use httpapp::{Request, Response};
use jsjson::{Raw, Value};
use routes::{Api, id, project_id};

use crate::input::feedback_input;

/// Records a request. The same `Idempotency-Key` again answers the request it made.
pub(crate) async fn create(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let (body, key) = (&request.json_body()?, request.header("idempotency-key"));
    let work = api.services.requests.create(ctx, &actor.id, project_id(request), body, key).await?;
    Ok(work.raw().clone())
}

pub(crate) async fn answer(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let requests = &api.services.requests;
    let work = requests.answer(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(work.raw().clone())
}

pub(crate) async fn review_decision(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let requests = &api.services.requests;
    let decision = requests.review_decision(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(decision.raw().clone())
}

pub(crate) async fn review_decisions(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Value> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let decisions = api.services.requests.review_decisions(ctx, &actor.id, project_id(request), body).await?;
    Ok(decisions.iter().map(|decision| decision.raw()).collect())
}

pub(crate) async fn revise_decision(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let body = &request.json_body()?;
    let requests = &api.services.requests;
    let decision = requests.revise_decision(ctx, &actor.id, project_id(request), id(request), body).await?;
    Ok(decision.raw().clone())
}

pub(crate) async fn give_feedback(api: &Api, ctx: &Ctx, request: &Request, _: &mut Response) -> Result<Raw> {
    let actor = api.actor(ctx, request).await?;
    let input = feedback_input(&request.json_body()?)?;
    let feedback = api.services.projects.feedback(ctx, &actor.id, project_id(request), &input).await?;
    Ok(feedback.raw().clone())
}
