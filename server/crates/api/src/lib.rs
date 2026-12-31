//! The API as a program: every HTTP route over the composed services and the canonical store. Long work is deferred to
//! control jobs.
//!
//! In Lambda it serves the Function URL events that CloudFront sends its `live` alias, signed through Origin Access Control,
//! and streams each answer (see [`httpapp::gateway`]). Elsewhere it is the HTTP server of a local installation, on
//! `--listen`, `MILO_API_LISTEN` or `127.0.0.1:4320`.
//!
//! | Variable | What it sets |
//! | --- | --- |
//! | `MILO_COGNITO_ISSUER`, `MILO_COGNITO_DOMAIN` | in production, the user pool and its managed login |
//! | `MILO_COGNITO_CLIENT_ID`, or the record `MILO_COGNITO_CLIENT_ID_PARAMETER` names | the client people sign in with |
//! | `MILO_OPERATOR_SUBJECTS` | the pool's subjects who are operators, separated by commas |
//! | `MILO_AGENT_CLIENT_ID`, `MILO_AGENT_SUBJECT` | the installation agent, when both are set |
//! | `MILO_OPERATOR_TOKEN_FILE` | in development, the file of the operator's token (`admin-token` in the data directory) |
//!
//! The others are those of [`config`] and [`persistence`].

mod assembled;
mod local;
mod operator;

pub use assembled::Assembled;
pub use local::{listen_address, serve};

#[cfg(test)]
mod assembled_tests;
#[cfg(test)]
mod local_tests;
#[cfg(test)]
mod operator_tests;
