//! A component's assembled platform.

use std::sync::{Arc, OnceLock, Weak};

use artifacts::Artifacts;
use async_trait::async_trait;
use base::{Result, err};
use connectors::providerhttp::Client;
use ctx::Ctx;
use domain::{Code, fail};
use futures::FutureExt;
use httpc::HttpClient;
use persistence::{Environment, Settings};
use platform::{Context, Dependencies, concurrency_setting, daily_token_limit_setting, random_uuid};
use runtime_client::{AgentCoreRunner, Authorize, ParameterReader, RecordReader, RunnerOptions};
use services::Services;
use store::Store;
use telemetry::Component;

use crate::operations::{Output, alarm_metrics, operations_log, standard_output, telemetry};
use crate::providers::source_providers;
use crate::settings::{namespace, prices, provider_origins, public_url};
use crate::transport::transport;

/// Which component is assembled.
pub struct Options {
    /// The service its telemetry is sent as.
    pub component: Component,
    /// Whether it is the leased controller, which checks its lease before each admission. The conductor steps are fenced per
    /// run instead, and the API admits nothing by itself.
    pub is_controller: bool,
    pub output: Output,
}

impl Options {
    /// A component that is no controller and writes its lines to the standard output.
    pub fn new(component: Component) -> Options {
        Options { component, is_controller: false, output: standard_output() }
    }
}

/// An assembled component: its settings and store, the Code Runtime's runner, and the services over them.
pub struct Platform {
    pub settings: Settings,
    pub store: Arc<Store>,
    pub runner: Arc<AgentCoreRunner>,
    pub services: Arc<Services>,
    /// Where the installation is reached.
    pub public_url: String,
    /// Reads the records the deployment leaves for its components.
    pub records: Arc<dyn RecordReader>,
}

impl Platform {
    /// Ends the runner's calls and then waits for the executions of the services.
    pub async fn close(&self, ctx: &Ctx) -> Result<()> {
        self.runner.close().await;
        self.services.close(ctx).await
    }
}

/// Assembles the component of the environment.
pub async fn load(ctx: &Ctx, environment: &Environment, options: Options) -> Result<Platform> {
    let settings = persistence::load(ctx, environment).await?;
    let (store, artifacts) = persistence::open(ctx, &settings).await?;
    let records: Arc<dyn RecordReader> = match settings.aws() {
        Some(aws) => Arc::new(ParameterReader::new(aws)),
        None => Arc::new(NoRecords),
    };
    assemble(ctx, environment, settings, store, artifacts, records, options).await
}

/// Assembles the component over its opened store and artifacts.
#[doc(hidden)]
pub async fn assemble(
    ctx: &Ctx,
    environment: &Environment,
    settings: Settings,
    store: Arc<Store>,
    artifacts: Arc<Artifacts>,
    records: Arc<dyn RecordReader>,
    options: Options,
) -> Result<Platform> {
    let Options { component, is_controller, output } = options;
    let origins = provider_origins(environment)?;
    let client = HttpClient::new(httpc::Options { environment_proxies: true, gzip: true });
    let http = Arc::new(Client::new(Arc::new(client), origins.clone(), false));
    let sources = source_providers(http.clone(), &origins, &settings).await?;
    let trackers = trackers::connector(http)?;
    let transport = transport(ctx, environment, &settings, &*records).await?;
    let concurrency = concurrency_setting(environment.or("MILO_CONCURRENCY", ""))?;
    let public_url = public_url(ctx, environment, settings.is_production(), &*records).await?;
    let prices = prices(environment)?;
    let daily_token_limit = daily_token_limit_setting(environment.or("MILO_DAILY_TOKEN_LIMIT", ""))?;
    let alarms = alarm_metrics(environment, &settings, output.clone());

    let context_of_scopes = Arc::new(OnceLock::new());
    let runner_options =
        RunnerOptions { capacity: concurrency, alarms: alarms.clone(), ..RunnerOptions::new(random_uuid) };
    let runner = Arc::new(AgentCoreRunner::new(
        store.clone(),
        artifacts,
        transport,
        authorize_by(context_of_scopes.clone()),
        runner_options,
    ));
    let lease = store.clone();
    let checks_lease = store::guard(move |ctx| {
        let store = lease.clone();
        async move { store.assert_control(&ctx).await }
    });
    let context = services::new_context(Dependencies {
        source: Some(Arc::new(sources)),
        events: Some(Arc::new(trackers)),
        runner: Some(runner.clone()),
        origins,
        control_guard: is_controller.then_some(checks_lease),
        telemetry: telemetry(environment, &settings, component, output.clone())?,
        alarm_metrics: alarms,
        concurrency,
        // Every component writes it, the API included, whose cancellations and clean-ups end runs too.
        operations_log: Some(operations_log(output)),
        canary_project: Some(environment.or("MILO_CANARY_PROJECT", "").trim().to_owned()),
        prices,
        daily_token_limit,
        namespace: namespace(environment).to_owned(),
        ..Dependencies::new(store.clone())
    })?;
    let _ = context_of_scopes.set(Arc::downgrade(&context));
    Ok(Platform { settings, store, runner, services: Arc::new(Services::new(context)), public_url, records })
}

/// The runner's check of a scope by the context, which is made after the runner and holds it. It is held weakly, so that the
/// two do not keep each other. Without it authority cannot be read, which is no refusal.
fn authorize_by(context: Arc<OnceLock<Weak<Context>>>) -> Authorize {
    Arc::new(move |ctx, scope| {
        let context = context.get().and_then(Weak::upgrade);
        async move {
            let context = context.ok_or_else(|| err!("the services are gone"))?;
            services::authorize_runtime(&ctx, &context, &scope).await
        }
        .boxed()
    })
}

/// The records of a local installation, which has no deployment that leaves any.
struct NoRecords;

#[async_trait]
impl RecordReader for NoRecords {
    async fn read(&self, _: &Ctx, _: &str) -> Result<Option<String>> {
        fail(Code::NotReady)
    }
}
