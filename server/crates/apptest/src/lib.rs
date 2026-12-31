//! The whole API for tests: an [`Installation`] is the composed application over a canonical table of its own, with an
//! operator who is signed in, and a [`Call`] is a request to it. Only tests depend on it.
//!
//! ```ignore
//! let Some(installation) = Installation::new(Setup::default()).await else { return };
//! let project = installation.create_project("Orders", "team/orders").await;
//! let path = format!("/projects/{}/state", project.text("id"));
//! installation.user("stranger").await;
//! installation.send(get(&path).by("stranger")).await.expect(403, "forbidden");
//! ```
//!
//! Without a local DynamoDB there is no installation, and the test is skipped. Nothing reaches a provider, a tracker or a
//! runtime: [`Repositories`], [`Trackers`] and [`Runtime`] stand for them, unless the [`Setup`] names others.
//!
//! [`RECORDING`] holds requests that were once recorded, each with the records it started from and what it answered and
//! left. [`replay()`] makes them again and answers how the outcomes differ; [`Recording::start`] gives a test of its own the
//! installation that one of them started from.

mod call;
mod doubles;
mod installation;
mod recording;
mod replay;
#[cfg(test)]
mod replay_tests;
mod repositories;

pub use call::{ADMIN_TOKEN, Call, Reply, delete, get, patch, post, put, token};
pub use doubles::{Runtime, Trackers};
pub use installation::{Installation, NOW, Setup, WEB_ORIGIN, project_input};
pub use recording::{Case, RECORDING, Recording};
pub use replay::replay;
pub use repositories::Repositories;
