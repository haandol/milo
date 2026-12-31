//! The delivery flows: tickets from their filing to their merge through Milo's own components, which are the API over
//! HTTP, the control loop, the store, the artifacts and the Code Runtime with its isolation, the pinned Codex and the
//! repository's checks. Only what is outside Milo is substituted: the source provider, the tracker, the model and the
//! people, who act through the API, the tracker and the provider.

mod cases;
mod delivery;
mod every;
mod model;
mod runner;
mod runtime;
mod tracker;

use std::sync::Arc;

use base::{Result, bail, err};
use ctx::Ctx;
use persistence::Environment;
use platform::OperationsLogEntry;
use store::Store;
use tokio::net::TcpListener;

use crate::fixture::{Fixture, Outside, Parts, add_member};
use crate::repository::{Files, GUIDE_PATH};
use crate::source::Source;
use cases::{CASES, Case};
use delivery::{Delivery, REVIEWERS};
use model::Script;
use runner::FlowRunner;
use runtime::CodeRuntime;
use tracker::FlowTracker;

pub use every::deliver_every;

/// The file in which the flows' repositories define their factory.
const DEFINITION_PATH: &str = "MILO.md";

/// The checks the repositories require.
const GATES: &str = "\
checks:
  - name: test
    command: [node, --test]
    kind: test
requiredCi: [test]
";

/// What the repositories hold beside the fixture's own files: which tickets are work and the states Milo moves them to,
/// and a test of the guide.
fn repository_files() -> Files {
    let definition = format!(
        "---\n{GATES}tracker:\n  active_states: [Todo, In Progress]\n  terminal_states: [Done]\n  states:\n    \
         started: In Progress\n    review: In Review\n    done: Done\n---\nKeep the guide to one line.\n"
    );
    let test = format!(
        "import assert from 'node:assert/strict'\nimport {{ readFileSync }} from 'node:fs'\n\
         import test from 'node:test'\n\ntest('the guide is about the order lookup', () => {{\n  \
         assert.match(readFileSync('{GUIDE_PATH}', 'utf8'), /^Order lookup guide/)\n}})\n"
    );
    [(DEFINITION_PATH, definition), ("tests/guide.test.mjs", test)]
        .map(|(path, text)| (path.to_owned(), text))
        .into()
}

/// Delivers the ticket of the named flow with a fixture over the store, and fails unless it ends as it must.
pub async fn deliver(ctx: &Ctx, store: Arc<Store>, name: &str, environment: &Environment) -> Result<()> {
    if !cfg!(target_os = "linux") {
        bail!("the delivery flow runs in the Code Runtime image");
    }
    let case = CASES.iter().find(|case| case.name == name).ok_or_else(|| err!("no flow is named {name:?}"))?;
    let object_store = environment.get("MILO_FLOW_OBJECT_ENDPOINT").filter(|endpoint| !endpoint.is_empty());
    let object_store = object_store.ok_or_else(|| err!("MILO_FLOW_OBJECT_ENDPOINT names no test object store"))?;
    let parts = Parts::new(ctx, store, Source::moving_targets()).await?;
    parts.source.set_base_files(repository_files());
    for id in REVIEWERS {
        add_member(ctx, &parts.store, id).await?;
    }
    let script = Arc::new(Script::default());
    let runtime = CodeRuntime::start(ctx, &parts, object_store, name, script.clone()).await?;
    let ended = deliver_through(ctx, case, parts, &runtime, script, environment).await;
    runtime.close().await;
    ended
}

async fn deliver_through(
    ctx: &Ctx,
    case: &Case,
    parts: Parts,
    runtime: &CodeRuntime,
    script: Arc<Script>,
    environment: &Environment,
) -> Result<()> {
    let tracker = Arc::new(FlowTracker::new(parts.trackers.clone(), parts.time.clock()));
    let (client, candidates) = (runtime.client.clone(), parts.candidates.clone());
    let outside = Outside {
        events: tracker.clone(),
        runner: Arc::new(FlowRunner { client, candidates, script }),
        // Its identifiers and codes tell why a flow stopped.
        operations_log: Some(Arc::new(|entry: OperationsLogEntry| eprint!("{}", entry.line()))),
    };
    let origin = "http://127.0.0.1:0".to_owned();
    let fixture = Arc::new(Fixture::new(ctx, parts, outside, None, origin, environment).await?);
    runtime.authorize_by(&fixture.services.context);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    let (serving, stop) = ctx.with_cancel();
    let server = {
        let fixture = fixture.clone();
        tokio::spawn(async move { fixture.serve(&serving, listener).await })
    };
    let ended = async {
        let delivery = Delivery::connect(ctx, fixture, tracker, url, case).await?;
        (case.run)(&delivery).await
    };
    let ended = ended.await;
    stop.cancel();
    let _ = server.await;
    ended
}
