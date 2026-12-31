//! The server behind the tests of the API's clients (`tests/setup-plugin-*`), and the delivery flows of the Code Runtime's
//! image.
//!
//! As a server it is the whole API, with controls under `/__fixture/` by which a test arranges what stands outside Milo.
//! Its store is a fresh table of the test DynamoDB, deleted when it ends. The source provider, what the trackers do at
//! their provider and the Code Runtime are deterministic substitutes: it reaches no provider and no model, and nothing it
//! shows is evidence of either. Long work runs in this process, and admission with a pass of the control loop runs every
//! second.
//!
//! The installation's operator is `admin` with the token `test-admin-token`; `viewer`, `contributor` and `outsider` are
//! signed in with `test-<id>-token`. People sign in with such a token, or with the user pool of `MILO_FIXTURE_COGNITO`.
//!
//! With `-flow` it serves nobody. In the runtime's image it delivers a ticket from its filing to its merge through the
//! real Code Runtime, and its exit says whether the delivery ended as it must; `-flow all` delivers every one, side by
//! side.
//!
//! | Variable | What it sets |
//! | --- | --- |
//! | `MILO_TEST_DYNAMODB_ENDPOINT` | the test DynamoDB, on this machine; `http://127.0.0.1:8007`, the one of `bun run local:up`, without it |
//! | `MILO_FIXTURE_COGNITO` | a user pool as JSON |
//! | `MILO_FLOW_OBJECT_ENDPOINT` | the test object store of a delivery flow |

mod arguments;
mod candidates;
mod canonical_table;
mod controls;
mod fixture;
mod flow;
mod identity;
mod quiet_trackers;
mod repository;
mod runner;
mod source;
#[cfg(test)]
mod testing;
mod tree;

use std::sync::Arc;

use base::Result;
use ctx::Ctx;
use persistence::Environment;
use store::Store;
use tokio::net::TcpListener;

use crate::canonical_table::CanonicalTable;
use crate::fixture::{Fixture, Outside, Parts};
use crate::quiet_trackers::QuietTrackers;
use crate::runner::FixtureRunner;
use crate::source::Source;

pub use arguments::{Arguments, Flow};

/// The test DynamoDB `bun run local:up` starts.
const TEST_ENDPOINT: &str = "http://127.0.0.1:8007";

/// Serves the fixture until `ctx` ends, or delivers the flows the arguments name.
pub async fn run(ctx: &Ctx, arguments: Arguments, environment: &Environment) -> Result<()> {
    if arguments.flow == Some(Flow::Every) {
        return flow::deliver_every(ctx).await;
    }
    let endpoint = environment.get("MILO_TEST_DYNAMODB_ENDPOINT").filter(|endpoint| !endpoint.is_empty());
    let table = CanonicalTable::create(ctx, endpoint.unwrap_or(TEST_ENDPOINT), arguments.flow.is_some()).await?;
    let ended = run_on(ctx, &table, arguments, environment).await;
    table.delete().await;
    ended
}

async fn run_on(ctx: &Ctx, table: &CanonicalTable, arguments: Arguments, environment: &Environment) -> Result<()> {
    match arguments.flow {
        Some(Flow::Named(name)) => flow::deliver(ctx, table.store()?, &name, environment).await,
        _ => serve(ctx, table, arguments.port, environment).await,
    }
}

async fn serve(ctx: &Ctx, table: &CanonicalTable, port: u16, environment: &Environment) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    // Port 0 leaves the choice to the system.
    let port = listener.local_addr()?.port();
    let fixture = for_tests(ctx, table.store()?, format!("http://127.0.0.1:{port}"), environment).await?;
    println!("Milo fixture server listening on {port} (DynamoDB Local; provider and model substitutes)");
    Arc::new(fixture).serve(ctx, listener).await;
    Ok(())
}

/// The fixture that serves tests at `origin`, over the store.
async fn for_tests(ctx: &Ctx, store: Arc<Store>, origin: String, environment: &Environment) -> Result<Fixture> {
    let parts = Parts::new(ctx, store, Source::default()).await?;
    let runner = Arc::new(FixtureRunner::new(parts.store.clone(), parts.candidates.clone()));
    let outside = Outside {
        events: Arc::new(QuietTrackers(parts.trackers.clone())),
        runner: runner.clone(),
        operations_log: None,
    };
    Fixture::new(ctx, parts, outside, Some(runner), origin, environment).await
}
