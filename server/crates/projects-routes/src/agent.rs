//! What the installation agent may write.
//!
//! The agent sets a factory up for a person who confirms each step in their own session, which Milo cannot see. So it
//! holds no administrator authority as such, only these writes, and each route still checks its current role in the
//! project:
//!
//! - create a project with its connection to the repository and its required external CI;
//! - change that project's connection and add its tracker connections;
//! - register required external CI through a revision of the active profile that keeps every name it requires and changes
//!   nothing else, and activate that revision;
//! - submit the draft of the factory definition and start a baseline candidate;
//! - publish a reviewed baseline candidate as its pull request, and adopt a baseline;
//! - activate the exact profile candidate Milo made of the definition merged on the default branch;
//! - make a person who has signed in to Milo an administrator.
//!
//! Every other write is refused before its route runs, so nothing changes.

use std::sync::{Arc, Weak};

use access::Access;
use access::auth::INSTALLATION;
use async_trait::async_trait;
use base::Result;
use connectors::values::{origin, parse_web_url};
use cstore::{Profile, Project, Provider, Role, SourceConnection, User};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, ensure, fail};
use httpapp::{Check, Method, Request};
use js::to_lower_case;
use jsjson::{Object, Value};
use platform::Context;
use profile::factory_definition_record_id;
use profile_domain::canonical;
use records::{Entry, listed, required, stored, stored_object};
use routes::{actor, id, project_id};
use store::Kind;

use crate::input::MemberChange;

/// Lets the agent make its writes. Their checks authenticate the agent by `shared`, the reference the application's access
/// is given out by.
pub fn allow_agent(access: &mut Access, shared: &Weak<Access>, context: &Arc<Context>) {
    access.allow(Method::POST, "/api/projects/:projectId/reconnect");
    access.allow(Method::POST, "/api/projects/:projectId/event-connections");
    access.allow(Method::PUT, "/api/projects/:projectId/factory-draft");
    access.allow(Method::POST, "/api/projects/:projectId/baselines/:id/publish");
    access.allow(Method::POST, "/api/projects/:projectId/baselines/:id/adopt");
    for (method, route, write) in [
        (Method::POST, "/api/projects", Write::ConnectedProject),
        (Method::POST, "/api/projects/:projectId/profiles", Write::RequiredCi),
        (Method::POST, "/api/projects/:projectId/runs", Write::Baseline),
        (Method::POST, "/api/projects/:projectId/profiles/:id/activate", Write::ProfileActivation),
        (Method::PUT, "/api/projects/:projectId/members/:id", Write::Administrator),
    ] {
        access.allow_if(method, route, Arc::new(Limit { write, access: shared.clone(), context: context.clone() }));
    }
}

/// A write the agent may make of what the route takes only.
enum Write {
    ConnectedProject,
    RequiredCi,
    Baseline,
    ProfileActivation,
    Administrator,
}

/// Holds a write of the agent to what the agent may make of it.
struct Limit {
    write: Write,
    access: Weak<Access>,
    context: Arc<Context>,
}

#[async_trait]
impl Check for Limit {
    async fn check(&self, ctx: &Ctx, request: &Request) -> Result<()> {
        let is_allowed = match self.write {
            Write::ConnectedProject => self.connects_project(ctx, request).await?,
            Write::RequiredCi => self.adds_required_ci(ctx, request).await?,
            Write::Baseline => is_baseline_run(&request.json_body()?),
            Write::ProfileActivation => self.activates_candidate(ctx, request).await?,
            Write::Administrator => self.names_person(ctx, request).await?,
        };
        ensure(is_allowed, Code::Forbidden)
    }
}

impl Limit {
    async fn agent(&self, ctx: &Ctx, request: &Request) -> Result<User> {
        let access = self.access.upgrade().ok_or(Code::InternalError)?;
        actor(&access, ctx, request).await
    }

    /// A project whose settings come from its repository and Milo's verification, never from the agent's input. The agent
    /// never makes a second project for a repository Milo already connects: the setup goes on with the one it administers,
    /// and a person's project, which the agent cannot see, is a `conflict`, so the setup stops instead of doubling it.
    async fn connects_project(&self, ctx: &Ctx, request: &Request) -> Result<bool> {
        let body = request.json_body()?;
        let Some(input) = body.as_object() else { return Ok(true) };
        let states_checks = match input.member("checks") {
            Value::Undefined => false,
            checks => checks.as_array().is_none_or(|checks| !checks.is_empty()),
        };
        if states_checks || input.bool("ontologyEnabled") == Some(false) {
            return Ok(false);
        }
        let projects = listed::<Project>(ctx, &*self.context.store, None).await?;
        if projects.iter().any(|project| is_same_repository(&project.value.connection, input)) {
            return fail(Code::Conflict);
        }
        Ok(true)
    }

    /// A revision of the active profile that only adds required external CI.
    async fn adds_required_ci(&self, ctx: &Ctx, request: &Request) -> Result<bool> {
        let body = request.json_body()?;
        let Some(revision) = body.as_object() else { return Ok(true) };
        let agent = self.agent(ctx, request).await?;
        let active = self.active_profile(ctx, &agent.id, project_id(request)).await?;
        Ok(only_adds_required_ci(revision, &active))
    }

    /// The candidate Milo recorded for the definition on the project's default branch, or a revision of the active profile
    /// that differs from it only by adding required external CI.
    async fn activates_candidate(&self, ctx: &Ctx, request: &Request) -> Result<bool> {
        let (store, project_id, profile_id) = (&*self.context.store, project_id(request), id(request));
        let agent = self.agent(ctx, request).await?;
        self.context.project(ctx, &agent.id, project_id, Role::Admin).await?;
        // The route itself answers for a profile that is missing or another project's.
        let profile = stored_object(ctx, store, Kind::Profiles, profile_id).await?;
        let Some(profile) = profile.filter(|profile| profile.text("projectId") == project_id) else {
            return Ok(true);
        };
        let definition = factory_definition_record_id(project_id);
        let definition = stored_object(ctx, store, Kind::FactoryDefinitions, &definition).await?;
        let is_proposed = definition.is_some_and(|definition| {
            definition.text("projectId") == project_id
                && ["proposed", "unchanged"].contains(&&*definition.text("status"))
                && definition.text("profileId") == profile_id
        });
        if is_proposed && profile.member("source").member("path") == &FACTORY_PATH.into() {
            return Ok(true);
        }
        let active = self.active_profile(ctx, &agent.id, project_id).await?;
        let template = |profile: &Object| profile.bool("instructionsTemplate") == Some(true);
        let factory = |profile: &Object| match profile.member("factory") {
            factory if factory.is_nullish() => canonical(&Object::new().into()),
            factory => canonical(factory),
        };
        Ok(only_adds_required_ci(&profile, &active)
            && template(&profile) == template(active.object())
            && factory(&profile) == factory(active.object()))
    }

    /// The administrator role alone, for a person with a Milo user, which their first sign-in made.
    async fn names_person(&self, ctx: &Ctx, request: &Request) -> Result<bool> {
        if !makes_administrator(&request.json_body()?) {
            return Ok(false);
        }
        let agent = self.agent(ctx, request).await?;
        let person = stored::<User>(ctx, &*self.context.store, id(request)).await?.map(|person| person.value);
        Ok(person.is_some_and(|person| {
            person.project_id == INSTALLATION
                && person.enabled
                && person.agent != Some(true)
                && person.id != agent.id
        }))
    }

    async fn active_profile(&self, ctx: &Ctx, agent_id: &str, project_id: &str) -> Result<Entry<Profile>> {
        let project = self.context.project(ctx, agent_id, project_id, Role::Admin).await?;
        required(ctx, &*self.context.store, &project.profile_id).await
    }
}

/// Whether a body starts a baseline candidate: requests and the work on them belong to people. A body that is no object is
/// left to the route.
fn is_baseline_run(body: &Value) -> bool {
    let Some(run) = body.as_object() else { return true };
    run.string("kind").is_some_and(|kind| kind == "baseline") && run.member("requestId").is_nullish()
}

/// Whether a body gives the administrator role and nothing else.
pub(crate) fn makes_administrator(body: &Value) -> bool {
    let administrator = MemberChange { role: Some(Role::Admin), domain_expert: None };
    MemberChange::read(body).is_ok_and(|change| change == administrator)
}

/// Whether a stored connection and a requested one name the same repository at the same origin of a provider.
fn is_same_repository(connection: &SourceConnection, input: &Object) -> bool {
    let web_origin = |text: &str| parse_web_url(text).ok().map(|url| origin(&url));
    let requested = input.string("origin").and_then(|text| web_origin(&text.well_formed()));
    let Some(repository) = input.string("repository").map(|repository| repository.well_formed()) else {
        return false;
    };
    input.string("provider").is_some_and(|provider| provider == connection.provider.as_str())
        && requested.is_some()
        && requested == web_origin(&connection.origin)
        && match connection.provider {
            Provider::Github => to_lower_case(&connection.repository) == to_lower_case(&repository),
            _ => connection.repository == *repository,
        }
}

/// Whether a profile revises the active one, keeps every name of external CI that one requires and changes nothing but
/// that list.
fn only_adds_required_ci(profile: &Object, active: &Entry<Profile>) -> bool {
    let Some(names) = profile.array("requiredCi") else { return false };
    let is_kept = |name: &String| names.iter().any(|kept| kept.as_js().is_some_and(|kept| kept == name));
    profile.string("parentId").is_some_and(|parent| parent == active.value.id)
        && settings(profile) == settings(active.object())
        && active.value.required_ci.iter().all(is_kept)
}

/// Everything a profile applies but its required external CI and what a repository's definition alone sets.
fn settings(profile: &Object) -> String {
    let names = ["name", "checks", "limits", "stages", "harnessInstructions", "extensions", "workflow"];
    canonical(&names.into_iter().map(|name| profile.member(name)).collect())
}
