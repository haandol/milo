//! The HTTP API as one application: the guards of `httpapp`, the authentication of `access`, and the routes of every
//! feature over the composed services.
//!
//! The tests of every feature's routes are here, since a request passes all of it. `contracts/http/openapi.yaml` names
//! each operation with the role it needs; a test holds the application to it.

use std::sync::Arc;

use access::Access;
use base::Error;
use factory_loop_domain::BatchDefinitionHeld;
use httpapp::{App, Changed, Changes};
use platform::is_work_list_kind;
use profile::{DraftRejected, ExtensionsRefused};
use routes::{Api, Routes};
use services::Services;

/// How the application serves.
pub struct Options {
    /// The origins it accepts, its clock and who hears of a change. Its `changes` and `message` are the application's own
    /// and replaced.
    pub http: httpapp::Options,
    pub access: access::Options,
    /// Leaves long work to the worker (see [`Api::defers_long_work`]).
    pub defers_long_work: bool,
}

/// The application of the services, and the access that authenticates its requests.
pub fn new(options: Options, services: Arc<Services>) -> (App, Arc<Access>) {
    let Options { http, access, defers_long_work } = options;
    let mut app = App::new(httpapp::Options { changes: Some(work_changes()), message, ..http });
    let access = Arc::new_cyclic(|shared| {
        let mut access = Access::new(access);
        projects_routes::allow_agent(&mut access, shared, &services.context);
        access
    });
    access::register(&mut app, &access);
    let api = Api { access: access.clone(), services, defers_long_work };
    app.set_response_check(Arc::new(api.clone()));
    let routes = &mut Routes::new(&mut app, api);
    projects_routes::register(routes);
    runs_routes::register(routes);
    review_routes::register(routes);
    tickets_routes::register(routes);
    (app, access)
}

/// Follows what a request writes, so that a change is announced only when it touched the work list, which a pass of the
/// control loop reads: signing in or out is no such change.
fn work_changes() -> Changes {
    Arc::new(|ctx| {
        let (ctx, changes) = store::with_changes(ctx);
        let changed: Changed = Box::new(move || changes.wrote(is_work_list_kind));
        (ctx, changed)
    })
}

/// The own text of the refusals people act on: a factory draft with its problems, a profile that refers to extensions, and
/// a definition an improvement batch holds. It is fixed or names the rules of the definition's parser, never the values of
/// a draft.
fn message(error: &Error) -> Option<String> {
    let draft = error.find::<DraftRejected>().map(ToString::to_string);
    let extensions = || error.find::<ExtensionsRefused>().map(ToString::to_string);
    let held = || error.find::<BatchDefinitionHeld>().map(ToString::to_string);
    draft.or_else(extensions).or_else(held)
}
