//! URLs as the server compares, resolves and stores them.
//!
//! [`Url`] reads a text as RFC 3986 states it and refuses what is none; it repairs nothing. A browser's parser removes
//! tabs, turns `\` into `/` and reads `http://127.1/` as `127.0.0.1`, so a check made with one parser says nothing about
//! a request made with the other: every URL of the server is read here, for the check and for the use.

mod escape;
mod query;
mod url;

pub use escape::{path_escape, path_unescape, query_escape, query_unescape};
pub use query::{Query, parse_query};
pub use url::{Url, UserInfo, parse, parse_request_uri};

use std::fmt;

/// Why a text is no URL or no part of one. It never states the text, which may hold a credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError(&'static str);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ParseError {}
