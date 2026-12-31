//! Who a request comes from and what it may do: a person by a session cookie or a bearer token, the installation agent
//! by its ID token alone. [`Access`] answers the user of a request and holds the agent to its allowlist before any
//! route runs; [`register`] puts it in front of an application and serves the authentication routes; [`auth`] is the
//! installation's sign-in with its identity provider.

mod access;
pub mod auth;
mod routes;

pub use access::{Access, Options, SESSION_COOKIE};
pub use routes::register;
