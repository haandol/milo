//! The routes of work: requests and their decisions, runs with their screens and settlements, baselines and ontologies, the
//! factory loop, the dashboard, and feedback.

mod candidates;
mod dashboard;
mod factory_loop;
mod input;
#[cfg(test)]
mod input_tests;
mod publication;
mod requests;
mod runs;
mod screens;

use httpapp::Method;
use routes::Routes;

pub fn register(routes: &mut Routes) {
    routes.handle(Method::POST, "/api/projects/:projectId/requests", requests::create);
    routes.handle(Method::POST, "/api/projects/:projectId/requests/:id/answer", requests::answer);
    routes.handle(Method::POST, "/api/projects/:projectId/decisions/review", requests::review_decisions);
    routes.handle(Method::POST, "/api/projects/:projectId/decisions/:id/review", requests::review_decision);
    routes.handle(Method::PUT, "/api/projects/:projectId/decisions/:id", requests::revise_decision);
    routes.handle(Method::POST, "/api/projects/:projectId/feedback", requests::give_feedback);

    routes.handle(Method::POST, "/api/projects/:projectId/runs", runs::start);
    routes.handle(Method::POST, "/api/projects/:projectId/runs/:id/cancel", runs::cancel);
    routes.handle(Method::POST, "/api/projects/:projectId/runs/:id/resume", runs::resume);
    routes.handle(Method::POST, "/api/projects/:projectId/runs/:id/settle", runs::settle);
    routes.handle(Method::POST, "/api/projects/:projectId/operations/:id/settle", runs::settle_write);
    routes.handle(Method::POST, "/api/projects/:projectId/runs/:id/publish", publication::publish_run);
    routes.handle(Method::GET, "/api/projects/:projectId/runs/:id/screens", screens::screens);
    routes.handle(Method::GET, "/api/projects/:projectId/runs/:id/ui-tests", screens::ui_test_report);
    routes.handle(
        Method::GET,
        "/api/projects/:projectId/runs/:id/ui-tests/screens/:screenId",
        screens::ui_test_screen,
    );

    routes.handle(Method::POST, "/api/projects/:projectId/baselines/:id/adopt", candidates::adopt_baseline);
    routes.handle(Method::POST, "/api/projects/:projectId/baselines/:id/publish", candidates::publish_baseline);
    routes.handle(Method::POST, "/api/projects/:projectId/ontologies/:id/adopt", candidates::adopt_ontology);

    routes.handle(Method::GET, "/api/projects/:projectId/dashboard", dashboard::view);
    routes.handle(Method::GET, "/api/projects/:projectId/dashboard/state", dashboard::state);
    routes.handle(Method::GET, "/api/projects/:projectId/dashboard/metrics", dashboard::metrics);

    routes.handle(Method::GET, "/api/projects/:projectId/patterns", factory_loop::patterns);
    routes.handle(Method::POST, "/api/projects/:projectId/patterns", factory_loop::start_pattern_period);
    routes.handle(Method::GET, "/api/projects/:projectId/pattern-periods", factory_loop::pattern_periods);
    routes.handle(
        Method::POST,
        "/api/projects/:projectId/factory-loop-definitions/:id/activate",
        factory_loop::activate_definition,
    );
    routes.handle(Method::POST, "/api/projects/:projectId/reviews/:id/run", factory_loop::request_review);
    routes.handle(Method::POST, "/api/projects/:projectId/reviews/:id/candidates", factory_loop::generate);
    routes.handle(Method::POST, "/api/projects/:projectId/reviews/:id/evolutions", factory_loop::prepare);
    routes.handle(Method::POST, "/api/projects/:projectId/evolutions/:id/confirm", factory_loop::confirm);
    routes.handle(Method::POST, "/api/projects/:projectId/evolutions/:id/activate", factory_loop::activate);
    routes.handle(Method::POST, "/api/projects/:projectId/evolutions/:id/reject", factory_loop::reject);
    routes.handle(Method::POST, "/api/projects/:projectId/evolutions/:id/rework", factory_loop::rework);
    routes.handle(
        Method::GET,
        "/api/projects/:projectId/runs/:id/improvement/actions",
        factory_loop::improvement_actions,
    );
    routes.handle(
        Method::POST,
        "/api/projects/:projectId/runs/:id/improvement/recompare",
        factory_loop::recompare_improvement,
    );
    routes.handle(Method::POST, "/api/projects/:projectId/runs/:id/improvement/end", factory_loop::end_improvement);
}
