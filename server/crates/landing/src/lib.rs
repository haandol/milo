//! How an open Milo pull request is kept ready to merge, and how the tasks of a pull request run.
//!
//! [`Landing`] works on a pull request in apply mode: it re-runs failed required CI once per head, repairs what still
//! fails and integrates a target that moved. What needs a model is a counted round it asks the runs feature for (see
//! [`PullTaskQueue`](pull_tasks::PullTaskQueue)). [`PullTasks`] runs those rounds, and the reviews and re-checks of
//! pull requests, when the run scheduler gets to them.

mod checks;
mod ci;
mod integration;
mod landing;
mod marks;
mod repository;
mod rounds;
mod tasks;

pub use crate::landing::Landing;
pub use crate::tasks::{PullReviewInputs, PullTasks};
