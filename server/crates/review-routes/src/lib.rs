//! The routes of review automation: pull requests with their classification, merge and tier floor, the examples and
//! rubrics they are judged by, evaluation cases, and how a project reviews.

mod input;
#[cfg(test)]
mod input_tests;
mod policies;
mod projects;
mod pulls;

use httpapp::Method;
use routes::Routes;

pub fn register(routes: &mut Routes) {
    routes.handle(Method::POST, "/api/projects/:projectId/pulls/:id/refresh", pulls::refresh);
    routes.handle(Method::POST, "/api/projects/:projectId/pulls/:id/classify", pulls::classify);
    routes.handle(Method::POST, "/api/projects/:projectId/pulls/:id/merge", pulls::merge);
    routes.handle(Method::POST, "/api/projects/:projectId/pulls/:id/counterexamples", pulls::counterexample);
    routes.handle(Method::POST, "/api/projects/:projectId/pulls/:id/tier-floor", pulls::raise_tier_floor);
    routes.handle(Method::DELETE, "/api/projects/:projectId/pulls/:id/tier-floor", pulls::withdraw_tier_floor);

    routes.handle(Method::POST, "/api/projects/:projectId/policies", policies::draft);
    routes.handle(Method::POST, "/api/projects/:projectId/policies/:id/validate", policies::validate);
    routes.handle(Method::POST, "/api/projects/:projectId/policies/:id/activate", policies::activate);
    routes.handle(Method::POST, "/api/projects/:projectId/policies/:id/pause", policies::pause);
    routes.handle(Method::POST, "/api/projects/:projectId/policies/:id/archive", policies::archive);

    routes.handle(Method::POST, "/api/projects/:projectId/examples", projects::mark_example);
    routes.handle(Method::POST, "/api/projects/:projectId/evaluation-cases/:id/archive", projects::archive_case);
    routes.handle(Method::POST, "/api/projects/:projectId/review-mode", projects::set_review_mode);
    routes.handle(Method::POST, "/api/projects/:projectId/solo-operation", projects::set_solo_operation);
}
