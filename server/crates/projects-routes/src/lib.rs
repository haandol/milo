//! The routes of projects and of the installation: projects and their members, reviewers, profiles and factory draft; what
//! a management screen reads of them, their records and audit log; the settings of the installation and the enablement
//! of its agent.
//!
//! [`allow_agent`] states what the installation agent may write. The routes of other features rest on it too: the agent
//! writes nothing it does not name.

mod agent;
mod input;
#[cfg(test)]
mod input_tests;
mod installation;
mod profiles;
mod projects;
mod reads;
mod state;

use httpapp::Method;
use routes::Routes;

pub use agent::allow_agent;

pub fn register(routes: &mut Routes) {
    routes.handle(Method::GET, "/api/projects", projects::list);
    routes.handle(Method::POST, "/api/projects", projects::create);
    routes.handle(Method::PATCH, "/api/projects/:projectId", projects::change);
    routes.handle(Method::POST, "/api/projects/:projectId/reconnect", projects::reconnect);
    routes.handle(Method::GET, "/api/projects/:projectId/factory-draft", projects::factory_draft);
    routes.handle(Method::PUT, "/api/projects/:projectId/factory-draft", projects::save_factory_draft);
    routes.handle(Method::PUT, "/api/projects/:projectId/reviewers/:id", projects::set_reviewer);
    routes.handle(Method::PUT, "/api/projects/:projectId/members/:id", projects::set_member);
    routes.handle(Method::POST, "/api/projects/:projectId/profiles", profiles::revise);
    routes.handle(Method::POST, "/api/projects/:projectId/profiles/:id/activate", profiles::activate);

    routes.handle(Method::GET, "/api/projects/:projectId/state", state::state);
    routes.handle(Method::GET, "/api/projects/:projectId/collections/:kind", reads::collection);
    routes.handle(Method::GET, "/api/projects/:projectId/revisions/:kind/:id", reads::revisions);
    routes.handle(Method::GET, "/api/projects/:projectId/control-jobs/:id", reads::control_job);
    routes.handle(Method::GET, "/api/projects/:projectId/audit", reads::audit);

    routes.handle(Method::GET, "/api/settings", installation::settings);
    routes.handle(Method::PUT, "/api/users/:id/enabled", installation::enable_agent);
}
