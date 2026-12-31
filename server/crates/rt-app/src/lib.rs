//! The work runtime's AgentCore application: one immutable work slot per AgentCore session, its control operations (probe,
//! start, status, cancel, stall and a cached workspace's removal), the private HTTP surface AgentCore calls, the
//! production and explicit development assemblies, and their graceful shutdown.
//!
//! HTTP never runs work. A start validates the job's signed object grants and answers before any object is read; the
//! round then downloads and verifies its input, runs it in the task behind the trusted model gateway, and uploads its
//! output once. A journal keeps only the session's identity and observations, so a restart never reconstructs grants or
//! repeats work: an unfinished slot becomes unknown until the canonical caller reconciles it.

mod assembly;
mod development;
mod errors;
mod http;
mod journal;
mod model_calls;
mod removal;
mod round;
mod runtime;
mod service;
mod shutdown;
mod slot;

pub use assembly::{
    ADR_WRITER_PATH, CODEX_EXECUTABLE, DevelopmentSettings, MODEL_CATALOG_FILE, ModelProvider,
    ONTOLOGY_WRITER_PATH, ProductionSettings, REVISION_FILE, STATE_ROOT, WORKER, start_development,
    start_production,
};
pub use development::{DevelopmentHost, DevelopmentOptions, MakeBackend, ModelAccess, SessionTask};
pub use errors::code_of;
pub use http::{PORT, SESSION_HEADER, Server};
pub use runtime::{Options, Runtime};
pub use service::{Answer, Health, Ping, Service};
pub use shutdown::close_on_signal;

#[doc(hidden)]
pub use shutdown::shut_down;

#[cfg(test)]
mod model_calls_tests;
