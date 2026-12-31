use std::sync::Arc;

use access::Access;
use async_trait::async_trait;
use base::Result;
use cstore::{Role, User};
use ctx::Ctx;
use domain::Code;
use httpapp::{App, Check, Method, Request, Work, handler};
use jsjson::{Object, obj};
use platform::Context;
use services::Services;

use crate::{Deferral, enqueue};

/// What the handlers work with.
#[derive(Clone)]
pub struct Api {
    pub access: Arc<Access>,
    pub services: Arc<Services>,
    /// Leaves the long remote and model operations (the adoption of baselines and ontologies, the publication of baselines
    /// and runs, the classification and merge of pull requests, the validation of rubrics and the polls of trackers) to
    /// control jobs, which the worker runs: the route records the intent and answers [`Api::defer`]. The production API
    /// does; otherwise the route runs the operation itself.
    pub defers_long_work: bool,
}

impl Api {
    pub fn context(&self) -> &Context {
        &self.services.context
    }

    /// The request's user (see [`actor`]).
    pub async fn actor(&self, ctx: &Ctx, request: &Request) -> Result<User> {
        actor(&self.access, ctx, request).await
    }

    /// Records the actor's intent to run long work on a target of the request's project (see [`enqueue`]) and answers
    /// `{"deferred": true, "jobId": …}`.
    pub async fn defer(&self, ctx: &Ctx, request: &Request, work: Deferral<'_>) -> Result<Object> {
        let actor = self.actor(ctx, request).await?;
        let job = enqueue(ctx, self.context(), &actor.id, project_id(request), &work).await?;
        Ok(obj! { "deferred" => true, "jobId" => job.value.id })
    }
}

/// The check of every answer below 400: one to a request of a project's route is sent only while the actor can still read
/// that project, so a request that took the actor's own access away answers as the access check refuses it.
#[async_trait]
impl Check for Api {
    async fn check(&self, ctx: &Ctx, request: &Request) -> Result<()> {
        let Some(project_id) = request.param("projectId") else { return Ok(()) };
        let actor = self.actor(ctx, request).await?;
        self.context().project(ctx, &actor.id, project_id, Role::Viewer).await?;
        Ok(())
    }
}

/// The request's user, authenticated as [`Access::actor`] does: a person by session cookie or bearer token, the
/// installation agent by its ID token alone.
pub async fn actor(access: &Access, ctx: &Ctx, request: &Request) -> Result<User> {
    let user = access.actor(ctx, request).await?;
    Ok(cstore::decode(user.to_json().as_bytes()).map_err(|_| Code::InternalError)?)
}

/// The project the request's path names.
pub fn project_id(request: &Request) -> &str {
    request.param("projectId").unwrap_or_default()
}

/// The record or user the request's path names.
pub fn id(request: &Request) -> &str {
    request.param("id").unwrap_or_default()
}

/// The application with the [`Api`] its handlers work with.
pub struct Routes<'a> {
    app: &'a mut App,
    api: Api,
}

impl Routes<'_> {
    pub fn new(app: &mut App, api: Api) -> Routes<'_> {
        Routes { app, api }
    }

    pub fn handle(&mut self, method: Method, route: &str, work: impl for<'a> Work<'a, Api> + 'static) {
        self.app.handle(method, route, handler(self.api.clone(), work));
    }
}
