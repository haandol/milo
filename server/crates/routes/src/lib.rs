//! What the HTTP routes of every feature share.
//!
//! - [`Routes`] registers a feature's handlers on the application. Each handler works with the [`Api`]: the composed
//!   services, who the request comes from, and whether long work is left to the worker.
//! - [`enqueue`] records such long work as a control job.
//! - [`input`] reads the parts of a request most routes have.
//!
//! The routes of a feature are a crate of their own, `<feature>-routes`, and `application` composes them. A handler reads
//! the parameters, the actor and the body in the order it states them, so a request that is refused for two reasons is
//! always refused for the same one. The tests of all routes are in `application`, against the composed application.

mod api;
mod control_jobs;
pub mod input;
#[cfg(test)]
mod input_tests;

pub use api::{Api, Routes, actor, id, project_id};
pub use control_jobs::{Deferral, enqueue};
