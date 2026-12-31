//! The Code Runtime of a delivery flow: the image's own, with the substitute of the model behind its gateway.

use std::path::Path;
use std::sync::{Arc, OnceLock, Weak};

use artifacts::Artifacts;
use awsconf::Credentials;
use base::{Result, ResultExt, err};
use ctx::Ctx;
use futures::FutureExt;
use platform::{Context, random_uuid};
use rt_app::{
    DevelopmentHost, DevelopmentOptions, MODEL_CATALOG_FILE, ModelAccess, STATE_ROOT, Server, SessionTask, WORKER,
};
use rt_gateway::Backend;
use rt_grants::DevelopmentObjectStore;
use rt_sandbox::sandbox::write_model_catalog;
use runtime_client::{AgentCoreRunner, LocalTransport, RunnerOptions};
use serde::Deserialize;

use super::model::Script;
use crate::fixture::Parts;

/// The bucket of the test object store that holds the inputs and outputs of the flows' work.
const BUCKET: &str = "milo-flow";

/// The revision the runtime says it is built from.
const REVISION: &str = "0000000000000000000000000000000000000000";

/// The running runtime and its client.
pub struct CodeRuntime {
    pub client: Arc<AgentCoreRunner>,
    server: Server,
    host: Arc<DevelopmentHost>,
    /// The context whose authority each transmission needs. The services that hold it are made after the client.
    context: Arc<OnceLock<Weak<Context>>>,
}

impl CodeRuntime {
    /// Starts it on loopback for this flow, with a state directory of the flow's own, over the object store at this
    /// endpoint.
    pub async fn start(
        ctx: &Ctx,
        parts: &Parts,
        object_store: &str,
        flow: &str,
        script: Arc<Script>,
    ) -> Result<CodeRuntime> {
        let model = pinned_model()?;
        let state_root = Path::new(STATE_ROOT).join(format!("flow-{flow}"));
        std::fs::create_dir_all(state_root.join("tasks")).context("make the state directory of the runtime")?;
        let credentials = Credentials::new("milo-local", "milo-local-secret", None, None, "milo-flow");
        let aws = awsconf::with_credentials("us-east-1", credentials, awsconf::environment_http_client());
        let options = artifacts::Options {
            endpoint: Some(object_store.to_owned()),
            path_style: true,
            ..artifacts::Options::default()
        };
        let artifacts = Artifacts::new(BUCKET, &aws, options)?;
        artifacts.initialize_local(ctx).await?;

        let host = Arc::new(DevelopmentHost::new(DevelopmentOptions {
            revision: REVISION.to_owned(),
            model_catalog: write_model_catalog(Path::new(MODEL_CATALOG_FILE), &state_root, &model)?,
            model,
            model_access: ModelAccess::Backend(Arc::new(move || {
                let script: Arc<dyn Backend> = script.clone();
                async move { Ok(script) }.boxed()
            })),
            object_store: DevelopmentObjectStore { origin: object_store.to_owned(), bucket: BUCKET.to_owned() },
            state_root,
            task: SessionTask::Worker(vec![WORKER.to_owned()]),
        })?);
        let mut secret = [0; 32];
        getrandom::fill(&mut secret)?;
        let token = hex::encode(secret);
        let server = Server::listen(host.clone(), ([127, 0, 0, 1], 0).into(), Some(&token)).await?;
        let transport = LocalTransport::new(&format!("http://{}", server.address()), &token, REVISION)?;
        let context = Arc::new(OnceLock::<Weak<Context>>::new());
        let authority = context.clone();
        let client = AgentCoreRunner::new(
            parts.store.clone(),
            Arc::new(artifacts),
            Arc::new(transport),
            Arc::new(move |ctx, scope| {
                let context = authority.get().and_then(Weak::upgrade);
                async move {
                    let context = context.ok_or_else(|| err!("the services are gone"))?;
                    services::authorize_runtime(&ctx, &context, &scope).await
                }
                .boxed()
            }),
            RunnerOptions { now: parts.time.clock(), ..RunnerOptions::new(random_uuid) },
        );
        Ok(CodeRuntime { client: Arc::new(client), server, host, context })
    }

    /// Has the client ask this context whether an execution may still be sent.
    pub fn authorize_by(&self, context: &Arc<Context>) {
        let _ = self.context.set(Arc::downgrade(context));
    }

    pub async fn close(&self) {
        self.client.close().await;
        self.server.close().await;
        rt_app::Service::close(&*self.host).await;
    }
}

/// An inference profile of a model that the image's pinned Codex knows.
fn pinned_model() -> Result<String> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Catalog {
        models: Vec<Model>,
    }

    #[derive(Deserialize)]
    struct Model {
        slug: String,
    }

    let bundled = std::fs::read(MODEL_CATALOG_FILE).context("read the bundled model catalog")?;
    let catalog: Catalog = jsjson::decode(&bundled).unwrap_or_default();
    let model = catalog.models.first();
    let model = model.ok_or_else(|| err!("the image carries no model catalog of the pinned Codex"))?;
    Ok(format!("flow.openai.{}", model.slug))
}
