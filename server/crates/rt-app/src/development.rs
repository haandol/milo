//! Many sessions behind one listener, for a local installation.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cruntime::{RuntimeControl, RuntimeControlOperation as Operation, RuntimeError};
use futures::future::{BoxFuture, join_all};
use rt_gateway::{Backend, LoadKey, ResponsesKeyBackend, ResponsesKeyOptions};
use rt_grants::DevelopmentObjectStore;
use rt_grants::urls::{has_credentials, origin, parse_absolute};
use rt_process::RuntimeFailure;
use rt_task::{ProcessTask, Task};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::assembly::{ADR_WRITER_PATH, CODEX_EXECUTABLE, ONTOLOGY_WRITER_PATH};
use crate::errors::code_of;
use crate::runtime::{Options, Runtime, SESSION, fail};
use crate::service::{Answer, Ping, Service};

/// Makes the model backend of one session.
pub type MakeBackend = Arc<dyn Fn() -> BoxFuture<'static, Result<Arc<dyn Backend>>> + Send + Sync>;

/// How the sessions reach their model.
#[derive(Clone)]
pub enum ModelAccess {
    /// Through a Responses endpoint behind a bearer key.
    Key {
        load_key: LoadKey,
        /// None is the provider's own.
        endpoint: Option<String>,
        /// Lets the endpoint be a loopback URL.
        allow_local_test_urls: bool,
    },
    /// Through a backend made for each session, such as Bedrock as in production.
    Backend(MakeBackend),
}

/// What runs the sessions' rounds.
#[derive(Clone)]
pub enum SessionTask {
    /// A worker process per round, started as this executable with these arguments.
    Worker(Vec<String>),
    /// A task made for each session.
    Made(Arc<dyn Fn() -> Arc<dyn Task> + Send + Sync>),
}

/// What a [`DevelopmentHost`] is made of.
#[derive(Clone)]
pub struct DevelopmentOptions {
    /// The built image's source revision.
    pub revision: String,
    /// The configured model; with an empty one no session is ready.
    pub model: String,
    pub model_access: ModelAccess,
    /// The model's Codex catalog on the host, for a worker.
    pub model_catalog: Option<PathBuf>,
    /// The one plain-HTTP object store origin and bucket the sessions' grants may name.
    pub object_store: DevelopmentObjectStore,
    /// Holds each session's journal and the tasks' work.
    pub state_root: PathBuf,
    pub task: SessionTask,
}

/// Hosts isolated AgentCore-compatible sessions behind one listener, for Compose. Each session's runtime keeps exactly
/// one job and its own restart fence in its own journal; canonical scheduling stays with the caller. AgentCore gives a
/// session its caller stopped a fresh compute for its next job, such as the next build round of a request; here, where a
/// stop reaches no one, the next job's start replaces a finished runtime. Model processes still receive only their own
/// native namespace.
pub struct DevelopmentHost {
    options: DevelopmentOptions,
    sessions: Mutex<Sessions>,
}

#[derive(Default)]
struct Sessions {
    runtimes: HashMap<String, Arc<Runtime>>,
    closing: bool,
}

impl DevelopmentHost {
    /// An object store origin that is not exactly a plain-HTTP origin without credentials is `invalid_input`.
    pub fn new(options: DevelopmentOptions) -> Result<DevelopmentHost> {
        let stated = &options.object_store.origin;
        let is_origin = parse_absolute(stated)
            .is_some_and(|url| url.scheme() == "http" && origin(&url) == *stated && !has_credentials(&url));
        if !is_origin {
            return Err(fail(RuntimeError::InvalidInput));
        }
        Ok(DevelopmentHost { options, sessions: Mutex::default() })
    }

    /// The session's runtime, made when it has none or still has the finished one that is to be replaced.
    async fn runtime(&self, session_id: &str, finished: Option<&Arc<Runtime>>) -> Result<Arc<Runtime>> {
        let mut sessions = self.sessions.lock().await;
        if sessions.closing {
            return Err(fail(RuntimeError::NotReady));
        }
        if !SESSION.is_match(session_id) {
            return Err(fail(RuntimeError::InvalidInput));
        }
        if let Some(current) = sessions.runtimes.get(session_id) {
            if finished.is_none_or(|finished| !Arc::ptr_eq(current, finished)) {
                return Ok(current.clone());
            }
            current.close().await;
            match std::fs::remove_file(self.journal(session_id)) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(RuntimeFailure(RuntimeError::NotReady).caused_by(error));
                }
                _ => sessions.runtimes.remove(session_id),
            };
        }
        let runtime = Arc::new(self.session(session_id).await?);
        sessions.runtimes.insert(session_id.to_owned(), runtime.clone());
        Ok(runtime)
    }

    /// The session's journal file.
    fn journal(&self, session_id: &str) -> PathBuf {
        let name = hex::encode(Sha256::digest(session_id));
        self.options.state_root.join("sessions").join(name + ".json")
    }

    async fn session(&self, session_id: &str) -> Result<Runtime> {
        let options = &self.options;
        let model_backend = match &options.model_access {
            ModelAccess::Backend(make) => make().await?,
            ModelAccess::Key { load_key, endpoint, allow_local_test_urls } => {
                Arc::new(ResponsesKeyBackend::new(ResponsesKeyOptions {
                    model: options.model.clone(),
                    load_key: load_key.clone(),
                    endpoint: endpoint.clone(),
                    allow_local_test_urls: *allow_local_test_urls,
                }))
            }
        };
        let task = match &options.task {
            SessionTask::Made(make) => make(),
            SessionTask::Worker(worker) => Arc::new(ProcessTask::new(rt_task::Options {
                model: options.model.clone(),
                worker: worker.clone(),
                workspace_cache: None,
                sandbox: rt_sandbox::sandbox::Options {
                    codex_executable: CODEX_EXECUTABLE.to_owned(),
                    adr_writer_path: ADR_WRITER_PATH.into(),
                    ontology_writer_path: ONTOLOGY_WRITER_PATH.into(),
                    work_root: Some(options.state_root.join("tasks")),
                    model_catalog: options.model_catalog.clone(),
                    ..Default::default()
                },
            })),
        };
        Runtime::new(Options {
            revision: options.revision.clone(),
            model: options.model.clone(),
            task,
            grants: rt_grants::Options {
                development_object_store: Some(options.object_store.clone()),
                ..Default::default()
            },
            model_backend: Some(model_backend),
            state_file: Some(self.journal(session_id)),
        })
    }
}

#[async_trait]
impl Service for DevelopmentHost {
    /// Runs the control in the session's own runtime, made on its first control. A start of another job than the
    /// finished one the runtime holds runs in a fresh runtime of the session.
    async fn invoke(self: Arc<Self>, control: RuntimeControl, session_id: &str) -> Result<Answer> {
        let runtime = self.runtime(session_id, None).await?;
        let answer = runtime.clone().invoke(control.clone(), session_id).await;
        let is_conflict = answer.as_ref().is_err_and(|error| code_of(error) == Some(RuntimeError::Conflict));
        let next = match &control.work_id {
            Some(work_id) if is_conflict && control.operation == Operation::Start => work_id,
            _ => return answer,
        };
        if !runtime.is_finished_other(next).await {
            return answer;
        }
        self.runtime(session_id, Some(&runtime)).await?.invoke(control, session_id).await
    }

    /// Answers whether any session is busy.
    async fn ping(&self) -> Ping {
        let runtimes: Vec<_> = self.sessions.lock().await.runtimes.values().cloned().collect();
        Ping::now(runtimes.iter().any(|runtime| runtime.is_busy()))
    }

    /// Closes every session's runtime together.
    async fn close(&self) {
        let runtimes: Vec<_> = {
            let mut sessions = self.sessions.lock().await;
            sessions.closing = true;
            sessions.runtimes.values().cloned().collect()
        };
        join_all(runtimes.iter().map(|runtime| runtime.close())).await;
    }
}
