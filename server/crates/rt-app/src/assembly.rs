//! The two assemblies of the runtime in its image, and the settings they read from the environment.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base::{Result, ResultExt};
use cruntime::RuntimeError;
use futures::FutureExt;
use rt_gateway::{Backend, bedrock, model_secret_file_loader};
use rt_grants::DevelopmentObjectStore;
use rt_sandbox::sandbox::{codex_installation_roots, write_model_catalog};
use rt_task::ProcessTask;

use crate::development::{DevelopmentHost, DevelopmentOptions, ModelAccess, SessionTask};
use crate::http::{PORT, Server};
use crate::runtime::{Options, Runtime, fail};

/// Holds the image's source revision.
pub const REVISION_FILE: &str = "/opt/milo/revision";
/// Holds the session's journal and the tasks' work.
pub const STATE_ROOT: &str = "/var/lib/milo-runtime";
/// The image's pinned Codex CLI.
pub const CODEX_EXECUTABLE: &str = "/usr/local/bin/codex";
/// The image's pinned adr-writer plugin.
pub const ADR_WRITER_PATH: &str = "/opt/milo/tools/adr-writer";
/// The image's pinned ontology-writer plugin.
pub const ONTOLOGY_WRITER_PATH: &str = "/opt/milo/tools/ontology-writer";
/// The model catalog bundled with the image's pinned Codex CLI.
pub const MODEL_CATALOG_FILE: &str = "/opt/milo/codex-models.json";
/// The runtime worker the image runs each round in.
pub const WORKER: &str = "/opt/milo/bin/runtime-worker";

/// Where AgentCore, or the container's published port, reaches the runtime. The container's network is the boundary: its
/// port is reached only through AgentCore, or on the loopback address of the machine that runs Compose.
const ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), PORT);

/// The production runtime's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionSettings {
    /// `MILO_MODEL`, or Bedrock's default model.
    pub model: String,
    /// `AWS_REGION`, or `AWS_DEFAULT_REGION`.
    pub region: String,
    /// `MILO_JOB_S3_ORIGIN`, the one S3 bucket origin grants may name.
    pub origin: String,
    /// `MILO_WORKSPACE_CACHE`, the session storage mount; without one each round makes a new workspace.
    pub workspace_cache: Option<PathBuf>,
    /// `MILO_RUNTIME_WORKER`, or [`WORKER`].
    pub worker: Vec<String>,
}

impl ProductionSettings {
    /// Reads the settings from the environment, where a variable that is set but empty counts as set. Production accepts
    /// no fixture switch and no raw model key, neither here nor as an argument; a missing Region or origin is
    /// `not_ready`.
    pub fn read(environment: impl Fn(&str) -> Option<String>) -> Result<ProductionSettings> {
        let region = environment("AWS_REGION").or_else(|| environment("AWS_DEFAULT_REGION"));
        let cache = environment("MILO_WORKSPACE_CACHE").filter(|path| !path.is_empty());
        Ok(ProductionSettings {
            model: environment("MILO_MODEL").unwrap_or_else(|| bedrock::DEFAULT_MODEL.to_owned()),
            region: required(region)?,
            origin: required(environment("MILO_JOB_S3_ORIGIN"))?,
            workspace_cache: cache.map(PathBuf::from),
            worker: worker(environment("MILO_RUNTIME_WORKER"))?,
        })
    }
}

/// A setting without which the runtime is not ready.
fn required(value: Option<String>) -> Result<String> {
    value.filter(|value| !value.is_empty()).ok_or_else(|| fail(RuntimeError::NotReady))
}

/// The worker's executable and its arguments, which the setting states as a JSON array.
fn worker(setting: Option<String>) -> Result<Vec<String>> {
    let Some(setting) = setting else { return Ok(vec![WORKER.to_owned()]) };
    let worker: Vec<String> = jsjson::decode(setting.as_bytes()).unwrap_or_default();
    let is_named = worker.first().is_some_and(|executable| !executable.is_empty());
    if is_named { Ok(worker) } else { Err(fail(RuntimeError::NotReady)) }
}

fn read_revision(path: &Path) -> Result<String> {
    let revision = std::fs::read_to_string(path).context("read the image revision")?;
    Ok(revision.trim().to_owned())
}

/// Writes the catalog of the configured model into the runtime's state; None without a model or for one Codex does not
/// bundle.
fn model_catalog(bundled: &Path, state_root: &Path, model: &str) -> Result<Option<PathBuf>> {
    if model.is_empty() { Ok(None) } else { write_model_catalog(bundled, state_root, model) }
}

/// Assembles the production runtime with its Bedrock model backend and serves it on [`PORT`]. Its session's journal is on
/// the container's own disk.
pub async fn start_production(settings: ProductionSettings) -> Result<Server> {
    let state_root = Path::new(STATE_ROOT);
    let ProductionSettings { model, region, origin, workspace_cache, worker } = settings;
    let revision = read_revision(Path::new(REVISION_FILE))?;
    let backend = bedrock::Model::new(&region, &model).await?;
    let task = ProcessTask::new(rt_task::Options {
        model: model.clone(),
        worker,
        workspace_cache,
        sandbox: rt_sandbox::sandbox::Options {
            codex_executable: CODEX_EXECUTABLE.to_owned(),
            adr_writer_path: ADR_WRITER_PATH.into(),
            ontology_writer_path: ONTOLOGY_WRITER_PATH.into(),
            runtime_read_roots: codex_installation_roots(CODEX_EXECUTABLE)?,
            work_root: Some(state_root.join("tasks")),
            model_catalog: model_catalog(Path::new(MODEL_CATALOG_FILE), state_root, &model)?,
            ..Default::default()
        },
    });
    let runtime = Runtime::new(Options {
        revision,
        model,
        task: Arc::new(task),
        grants: rt_grants::Options { allowed_s3_origins: vec![origin], ..Default::default() },
        model_backend: Some(Arc::new(backend)),
        state_file: Some(state_root.join("session.json")),
    })?;
    Server::listen(Arc::new(runtime), ADDRESS, None).await
}

/// The explicit development runtime's settings.
#[derive(Clone)]
pub struct DevelopmentSettings {
    /// `MILO_RUNTIME_CONTROL_TOKEN`, or the trimmed content of `MILO_RUNTIME_CONTROL_TOKEN_FILE`.
    pub bearer_token: String,
    pub model_provider: ModelProvider,
    /// `MILO_JOB_S3_ORIGIN` and `MILO_ARTIFACT_BUCKET`, the local object store.
    pub object_store: DevelopmentObjectStore,
    /// `MILO_MODEL`; empty when none is configured.
    pub model: String,
    /// `MILO_RUNTIME_STATE_DIR`, or [`STATE_ROOT`].
    pub state_root: PathBuf,
    /// `MILO_RUNTIME_WORKER`, or [`WORKER`].
    pub worker: Vec<String>,
    pub revision_file: PathBuf,
    /// The bundled model catalog.
    pub model_catalog_file: PathBuf,
    pub address: SocketAddr,
}

/// Where the development runtime's model requests are authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    /// `MILO_MODEL_PROVIDER=bedrock-runtime`: the supervisor signs model requests for this Region (`AWS_REGION`) with the
    /// credentials it was started with, as in production, and task processes never receive them.
    Bedrock { region: String },
    /// `MILO_MODEL_SECRET_FILE`: the model secret of the Responses endpoint.
    SecretFile(PathBuf),
}

impl DevelopmentSettings {
    /// Reads the settings from the environment. Only `MILO_RUNTIME_MODE=development` enters this mode, which the
    /// production executable never reads; a missing token, model provider, origin or bucket is `not_ready`.
    pub fn read(environment: impl Fn(&str) -> Option<String>) -> Result<DevelopmentSettings> {
        if environment("MILO_RUNTIME_MODE").as_deref() != Some("development") {
            return Err(fail(RuntimeError::NotReady));
        }
        let token_file = environment("MILO_RUNTIME_CONTROL_TOKEN_FILE").filter(|path| !path.is_empty());
        let bearer_token = match (environment("MILO_RUNTIME_CONTROL_TOKEN"), token_file) {
            (None, Some(path)) => {
                Some(std::fs::read_to_string(path).context("read the control token")?.trim().to_owned())
            }
            (token, _) => token,
        };
        let bearer_token = required(bearer_token)?;
        let model_provider = if environment("MILO_MODEL_PROVIDER").as_deref() == Some("bedrock-runtime") {
            ModelProvider::Bedrock { region: environment("AWS_REGION").unwrap_or_default() }
        } else {
            ModelProvider::SecretFile(required(environment("MILO_MODEL_SECRET_FILE"))?.into())
        };
        Ok(DevelopmentSettings {
            bearer_token,
            model_provider,
            object_store: DevelopmentObjectStore {
                origin: required(environment("MILO_JOB_S3_ORIGIN"))?,
                bucket: required(environment("MILO_ARTIFACT_BUCKET"))?,
            },
            model: environment("MILO_MODEL").unwrap_or_default(),
            state_root: environment("MILO_RUNTIME_STATE_DIR").map_or_else(|| STATE_ROOT.into(), PathBuf::from),
            worker: worker(environment("MILO_RUNTIME_WORKER"))?,
            revision_file: REVISION_FILE.into(),
            model_catalog_file: MODEL_CATALOG_FILE.into(),
            address: ADDRESS,
        })
    }
}

/// Assembles the development host and serves it behind its bearer token.
pub async fn start_development(settings: DevelopmentSettings) -> Result<Server> {
    let model = settings.model;
    let model_access = match settings.model_provider {
        ModelProvider::Bedrock { region } => {
            let model = model.clone();
            ModelAccess::Backend(Arc::new(move || {
                let (region, model) = (region.clone(), model.clone());
                async move {
                    let backend: Arc<dyn Backend> = Arc::new(bedrock::Model::new(&region, &model).await?);
                    Ok(backend)
                }
                .boxed()
            }))
        }
        ModelProvider::SecretFile(path) => ModelAccess::Key {
            load_key: model_secret_file_loader(path, model.clone()),
            endpoint: None,
            allow_local_test_urls: false,
        },
    };
    let host = DevelopmentHost::new(DevelopmentOptions {
        revision: read_revision(&settings.revision_file)?,
        model_catalog: model_catalog(&settings.model_catalog_file, &settings.state_root, &model)?,
        model,
        model_access,
        object_store: settings.object_store,
        state_root: settings.state_root,
        task: SessionTask::Worker(settings.worker),
    })?;
    Server::listen(Arc::new(host), settings.address, Some(&settings.bearer_token)).await
}
