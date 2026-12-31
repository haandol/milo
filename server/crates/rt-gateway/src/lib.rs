//! The work runtime's trusted model gateway. The runtime's supervisor alone holds what authenticates a model request; the
//! coding CLI gets only the gateway's loopback URL, which its generated commands cannot reach from their separate network
//! namespace. The gateway forwards Responses requests for the one configured model to a [`Backend`] that authenticates
//! them, never widens what a request may do, and records the calls it forwards.
//!
//! The backend of an installation is [`bedrock::Model`]; [`ResponsesKeyBackend`] is the one for development.

pub mod bedrock;
mod forward;
mod gateway;
mod responses;
mod retry;
mod secret;

pub use gateway::{Backend, Gateway, probe_model};
pub use responses::{LoadKey, ResponsesKeyBackend, ResponsesKeyOptions};
pub use secret::{model_secret_file_loader, parse_model_secret};

#[cfg(test)]
mod forward_tests;
#[cfg(test)]
mod retry_tests;
