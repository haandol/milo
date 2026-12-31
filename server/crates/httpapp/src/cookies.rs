//! Cookies, read and written as the npm package `cookie` does.

use std::collections::HashMap;

use crate::url::decode_uri_component;

/// Reads a Cookie header: the first value of a name wins, and a value with an escape that does not decode is kept as
/// written.
pub(crate) fn parse(header: &str) -> HashMap<String, String> {
    let mut cookies = HashMap::new();
    for pair in header.split(';') {
        // A part without "=" states no cookie.
        let Some((name, value)) = pair.split_once('=') else { continue };
        let trim = |text: &str| text.trim_matches([' ', '\t']).to_owned();
        cookies.entry(trim(name)).or_insert_with(|| {
            let value = trim(value);
            decode_uri_component(&value).unwrap_or(value)
        });
    }
    cookies
}

/// Whether a browser sends the cookie with a request that another site started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite {
    /// Never.
    Strict,
    /// Only when the request opens a page here.
    #[default]
    Lax,
}

/// The attributes of an answer's cookie.
#[derive(Clone, Copy, Debug, Default)]
pub struct CookieOptions {
    pub http_only: bool,
    pub secure: bool,
    pub same_site: SameSite,
    /// The path the cookie is sent to; the path of the request's directory when none.
    pub path: Option<&'static str>,
    /// For how many seconds the browser keeps the cookie; until it closes when none.
    pub max_age: Option<i64>,
}

/// A cookie an answer sets, or one it clears.
pub(crate) struct Cookie {
    name: &'static str,
    value: String,
    options: CookieOptions,
    cleared: bool,
}

impl Cookie {
    pub(crate) fn new(name: &'static str, value: String, options: CookieOptions) -> Cookie {
        Cookie { name, value, options, cleared: false }
    }

    /// The cookie that makes a browser drop the one of this name and path.
    pub(crate) fn clearing(name: &'static str, options: CookieOptions) -> Cookie {
        let options = CookieOptions { path: options.path.or(Some("/")), max_age: Some(0), ..options };
        Cookie { name, value: String::new(), options, cleared: true }
    }

    /// Whether a browser keeps only one of the two: they have the same name and path.
    pub(crate) fn replaces(&self, other: &Cookie) -> bool {
        self.name == other.name && self.options.path.unwrap_or("/") == other.options.path.unwrap_or("/")
    }

    /// The value of the Set-Cookie header.
    pub(crate) fn serialize(&self) -> String {
        let mut out = format!("{}={}", self.name, js::encode_uri_component(&self.value));
        if let Some(seconds) = self.options.max_age {
            out.push_str(&format!("; Max-Age={seconds}"));
        }
        if let Some(path) = self.options.path {
            out.push_str(&format!("; Path={path}"));
        }
        if self.cleared {
            out.push_str("; Expires=Thu, 01 Jan 1970 00:00:00 GMT");
        }
        if self.options.http_only {
            out.push_str("; HttpOnly");
        }
        if self.options.secure {
            out.push_str("; Secure");
        }
        out.push_str(match self.options.same_site {
            SameSite::Strict => "; SameSite=Strict",
            SameSite::Lax => "; SameSite=Lax",
        });
        out
    }
}
