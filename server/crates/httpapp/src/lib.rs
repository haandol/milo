//! Requests, answers and routing of the HTTP API.
//!
//! An [`App`] holds the routes and the guards every request passes: the Origin check of unsafe methods, the limit and
//! the types of a body, the checks before and after a handler, the fixed public failures and the security headers.
//! The spelling of its answers, their status, header order and bytes, is recorded; the readers of paths, queries and
//! cookies are written out here for that reason, not taken from a framework.

mod app;
mod console;
mod cookies;
pub mod gateway;
mod handler;
pub mod local;
mod request;
mod response;
mod url;

pub use app::{App, CONTENT_SECURITY_POLICY, Changed, Changes, Options, Wake};
pub use console::Console;
pub use cookies::{CookieOptions, SameSite};
pub use handler::{Check, Handler, Work, handler};
pub use http::Method;
pub use request::{Headers, Request};
pub use response::{Answer, Header, Reply, Response};
pub use url::{form_encode, request_target};

/// The largest request body, in bytes.
pub const BODY_LIMIT: usize = 2 * 1024 * 1024;
