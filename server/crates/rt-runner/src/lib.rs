//! One round of the runtime's work inside the task process, after the actual sandbox probe.
//!
//! A [`Runner`] prepares the round's workspace (or reuses the request's cached one), installs the declared language
//! tools, runs the workspace hooks, drives Codex in the sandbox (a one-shot invocation, or an app-server thread for a
//! modifying round), works a change run's plan, build and evaluation phases, runs the evaluation probes, a profile's
//! workflow steps, a baseline's factory verification and the registered checks, and answers the candidate with the
//! evidence it observed itself.
//!
//! Everything a result carries is the runner's own observation: changes are read from the workspace tree, checks are the
//! commands it ran, artifact digests are its own. A candidate's claims about its changes or checks are never trusted. Raw
//! process output, prompts and model reasoning never leave the runner except as the bounded tails the contract names.

mod answers;
mod candidates;
mod checks;
#[cfg(test)]
mod checks_tests;
mod effort;
mod evaluate;
mod factory;
mod failure;
mod fixed_files;
#[cfg(test)]
mod fixed_files_tests;
mod hooks;
mod model;
mod plan;
mod preview;
mod pull;
mod round;
mod runner;
mod ui_lane;
mod usage;
mod work;
mod workflow;

pub use checks::DEFAULT_CHECK_TIMEOUT;
pub use preview::{PREVIEW_OUTPUT, preview_script};
pub use runner::{Hooks, IMAGE_ONTOLOGY_VALIDATOR, Options, RoundResult, Runner};
pub use work::INPUT_REQUESTED_SUMMARY;
