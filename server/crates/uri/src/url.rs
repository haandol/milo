//! A URL and its parts.

use std::borrow::Cow;
use std::fmt;
use std::net::Ipv6Addr;

use crate::ParseError;
use crate::escape::{Part, escape, is_escaped, unescape};
use crate::query::{self, Query};

/// A URL, or a reference that is resolved against one: `scheme://user@host/path?query#fragment`, each part optional, or
/// `scheme:opaque?query#fragment` when no `/` follows the scheme.
///
/// The user, host, path and fragment are kept decoded, and the spelling they were read with beside them when it is not
/// the one this module would write, so its [`Display`](fmt::Display) states what was read. Nothing is normalized but the
/// scheme, which is in lower case: the host keeps its case and its port, the path its `.` and `..`.
///
/// An escape may state bytes that are no text; the parts that are answered as text show them as U+FFFD.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Url {
    scheme: String,
    opaque: String,
    user: Option<UserInfo>,
    host: Vec<u8>,
    path: Escaped,
    /// The query as it was read; None without a `?`.
    query: Option<String>,
    fragment: Escaped,
    /// Whether a scheme is followed by a path without the `//` of a host.
    no_authority: bool,
}

/// A user name and a password in front of a host.
#[derive(Clone, PartialEq, Eq)]
pub struct UserInfo {
    name: Vec<u8>,
    password: Option<Vec<u8>>,
}

/// A decoded path or fragment.
#[derive(Clone, Default, PartialEq, Eq)]
struct Escaped {
    decoded: Vec<u8>,
    /// How it was spelled, when that is not how [`escape`] spells it.
    spelling: Option<String>,
}

impl Escaped {
    fn read(text: &str, part: Part) -> Result<Escaped, ParseError> {
        let decoded = unescape(text, part)?;
        let spelling = (escape(&decoded, part) != text).then(|| text.to_owned());
        Ok(Escaped { decoded, spelling })
    }

    /// The text as it was spelled, or escaped here when the spelling holds a character `part` has to escape.
    fn write(&self, part: Part) -> Cow<'_, str> {
        match &self.spelling {
            Some(spelling) if is_escaped(spelling, part) => Cow::Borrowed(spelling),
            _ => Cow::Owned(escape(&self.decoded, part)),
        }
    }
}

/// Reads a URL or a reference to one.
pub fn parse(text: &str) -> Result<Url, ParseError> {
    let (reference, fragment) = text.split_once('#').unwrap_or((text, ""));
    let mut url = read(reference, false)?;
    url.fragment = Escaped::read(fragment, Part::Fragment)?;
    Ok(url)
}

/// Reads the target of an HTTP request: an absolute URL or an absolute path. A `#` belongs to it.
pub fn parse_request_uri(text: &str) -> Result<Url, ParseError> {
    if text.is_empty() {
        return Err(ParseError("an empty URL"));
    }
    read(text, true)
}

fn read(text: &str, of_request: bool) -> Result<Url, ParseError> {
    if text.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(ParseError("a control character in a URL"));
    }
    let mut url = Url::default();
    if text == "*" {
        url.path.decoded = b"*".to_vec();
        return Ok(url);
    }
    let (scheme, rest) = split_scheme(text)?;
    url.scheme = scheme.to_ascii_lowercase();
    let absolute = !scheme.is_empty();
    let (mut rest, query) = match rest.split_once('?') {
        Some((rest, query)) => (rest, Some(query.to_owned())),
        None => (rest, None),
    };
    url.query = query;

    if !rest.starts_with('/') {
        if absolute {
            url.opaque = rest.to_owned();
            return Ok(url);
        }
        if of_request {
            return Err(ParseError("not the target of a request"));
        }
        // `cache_object:a/b` is a malformed scheme and no path (RFC 3986, 3.3).
        if first_segment(rest).contains(':') {
            return Err(ParseError("a colon in the first segment of a relative path"));
        }
    }
    // Three slashes in front of a reference without a scheme are a path.
    let names_host = absolute || !of_request && !rest.starts_with("///");
    if let Some(authority) = rest.strip_prefix("//").filter(|_| names_host) {
        let (authority, path) = authority.split_at(authority.find('/').unwrap_or(authority.len()));
        (url.user, url.host) = read_authority(&url.scheme, authority)?;
        rest = path;
    } else {
        url.no_authority = absolute;
    }
    url.path = Escaped::read(rest, Part::Path)?;
    Ok(url)
}

/// The scheme in front of the first `:`, empty when the text starts with none, and what follows it.
fn split_scheme(text: &str) -> Result<(&str, &str), ParseError> {
    let end = text.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')));
    match end.map(|end| text.split_at(end)) {
        Some(("", rest)) if rest.starts_with(':') => Err(ParseError("a URL without its scheme")),
        Some((scheme, rest)) if rest.starts_with(':') && scheme.starts_with(|c: char| c.is_ascii_alphabetic()) => {
            Ok((scheme, &rest[1..]))
        }
        _ => Ok(("", text)),
    }
}

fn first_segment(path: &str) -> &str {
    path.split_once('/').map_or(path, |(first, _)| first)
}

fn read_authority(scheme: &str, authority: &str) -> Result<(Option<UserInfo>, Vec<u8>), ParseError> {
    let Some((user, host)) = authority.rsplit_once('@') else {
        return Ok((None, read_host(scheme, authority)?));
    };
    let host = read_host(scheme, host)?;
    // An `@` belongs in no user information, but passwords with one are common and the last `@` ends it.
    if !user.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._:~!$&'()*+,;=%@".contains(&byte)) {
        return Err(ParseError("invalid user information"));
    }
    let (name, password) = match user.split_once(':') {
        Some((name, password)) => (name, Some(unescape(password, Part::UserInfo)?)),
        None => (user, None),
    };
    Ok((Some(UserInfo { name: unescape(name, Part::UserInfo)?, password }), host))
}

/// Reads `host[:port]`.
fn read_host(scheme: &str, host: &str) -> Result<Vec<u8>, ParseError> {
    match host.rfind('[') {
        Some(0) => return read_ip_literal(host),
        Some(_) => return Err(ParseError("a bracket inside a host name")),
        None => {}
    }
    // Databases take a list of hosts with their ports, so only an HTTP URL is held to one colon.
    let colon = if matches!(scheme, "http" | "https") { host.find(':') } else { host.rfind(':') };
    if colon.is_some_and(|colon| !is_optional_port(&host[colon..])) {
        return Err(ParseError("invalid port after a host"));
    }
    unescape(host, Part::Host)
}

/// Reads `[address]`, `[address%25zone]` and either with a port. Only an IPv6 address stands in brackets.
fn read_ip_literal(host: &str) -> Result<Vec<u8>, ParseError> {
    let (literal, port) = host.rsplit_once(']').ok_or(ParseError("a host without its closing bracket"))?;
    if !is_optional_port(port) {
        return Err(ParseError("invalid port after a host"));
    }
    let literal = &literal[1..];
    let (address, zone) = literal.split_at(literal.find("%25").unwrap_or(literal.len()));
    let address = unescape(address, Part::Host)?;
    let zone = unescape(zone, Part::Zone)?;
    let is_address = str::from_utf8(&address).is_ok_and(|address| address.parse::<Ipv6Addr>().is_ok());
    // A zone starts with the `%` its `%25` stands for.
    if !is_address || zone.len() == 1 {
        return Err(ParseError("no IPv6 address in the brackets of a host"));
    }
    Ok([b"[", &*address, &*zone, b"]", port.as_bytes()].concat())
}

/// Whether the text is empty or a `:` and digits, of which there may be none.
fn is_optional_port(text: &str) -> bool {
    text.is_empty() || text.strip_prefix(':').is_some_and(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
}

impl UserInfo {
    pub fn name(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.name)
    }

    /// The password; None when no `:` follows the name.
    pub fn password(&self) -> Option<Cow<'_, str>> {
        self.password.as_deref().map(String::from_utf8_lossy)
    }

    /// Whether it names neither a user nor a password, as in `https://@host` and `https://:@host`.
    pub fn is_empty(&self) -> bool {
        self.name.is_empty() && self.password.as_ref().is_none_or(Vec::is_empty)
    }
}

impl Url {
    /// The scheme in lower case; empty for a reference without one.
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// What follows the scheme of a URL like `mailto:a@b`, as it was read; empty for one with a path.
    pub fn opaque(&self) -> &str {
        &self.opaque
    }

    pub fn user(&self) -> Option<&UserInfo> {
        self.user.as_ref()
    }

    /// The host as it was read, with its port and the brackets of an IPv6 address.
    pub fn host(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.host)
    }

    /// The host without its port and brackets.
    pub fn hostname(&self) -> Cow<'_, str> {
        let host = self.split_port().0;
        let address = host.strip_prefix(b"[").and_then(|host| host.strip_suffix(b"]"));
        String::from_utf8_lossy(address.unwrap_or(host))
    }

    /// The digits after the host; empty when there are none.
    pub fn port(&self) -> &str {
        str::from_utf8(self.split_port().1).unwrap_or_default()
    }

    fn split_port(&self) -> (&[u8], &[u8]) {
        match self.host.iter().rposition(|byte| *byte == b':') {
            Some(colon) if self.host[colon + 1..].iter().all(u8::is_ascii_digit) => {
                (&self.host[..colon], &self.host[colon + 1..])
            }
            _ => (&self.host, b""),
        }
    }

    pub fn set_host(&mut self, host: &str) {
        self.host = host.as_bytes().to_vec();
    }

    /// The decoded path, in which a `%2F` cannot be told from a `/` any more.
    pub fn path(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.path.decoded)
    }

    /// The path as it was spelled.
    pub fn escaped_path(&self) -> Cow<'_, str> {
        // The target of `OPTIONS *`.
        if self.path.decoded == b"*" && self.path.spelling.is_none() {
            return Cow::Borrowed("*");
        }
        self.path.write(Part::Path)
    }

    /// Gives the URL a decoded path.
    pub fn set_path(&mut self, path: &str) {
        self.path = Escaped { decoded: path.as_bytes().to_vec(), spelling: None };
    }

    /// The query as it was read, without its `?`; empty when there is none.
    pub fn raw_query(&self) -> &str {
        self.query.as_deref().unwrap_or_default()
    }

    /// The settings of the query that can be read.
    pub fn query(&self) -> Query {
        query::read(self.raw_query()).0
    }

    /// Gives the URL a query, which is escaped already; None takes its `?` away too.
    pub fn set_raw_query(&mut self, query: Option<String>) {
        self.query = query;
    }

    /// The decoded fragment; empty when there is none.
    pub fn fragment(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.fragment.decoded)
    }

    /// The path and query an HTTP request for this URL states.
    pub fn request_uri(&self) -> String {
        let mut target = match self.opaque.as_str() {
            "" => match self.escaped_path() {
                path if path.is_empty() => "/".to_owned(),
                path => path.into_owned(),
            },
            opaque if opaque.starts_with("//") => format!("{}:{opaque}", self.scheme),
            opaque => opaque.to_owned(),
        };
        if let Some(query) = &self.query {
            target.push('?');
            target.push_str(query);
        }
        target
    }

    /// The URL `reference` means where this one is the base (RFC 3986, 5.2). The answer's path has no `.` and `..` left,
    /// so resolving an empty reference removes them.
    pub fn resolve_reference(&self, reference: &Url) -> Url {
        let mut url = reference.clone();
        if reference.scheme.is_empty() {
            url.scheme = self.scheme.clone();
        }
        if !reference.scheme.is_empty() || !reference.host.is_empty() || reference.user.is_some() {
            url.set_resolved_path(&reference.escaped_path(), "");
            return url;
        }
        let no_path = reference.path.decoded.is_empty();
        if no_path && reference.query.is_none() {
            // An empty query of the base is left out, with its `?`.
            url.query = self.query.clone().filter(|query| !query.is_empty());
            if reference.fragment.decoded.is_empty() {
                url.fragment = self.fragment.clone();
            }
        }
        if no_path && !self.opaque.is_empty() {
            url.opaque = self.opaque.clone();
            return url;
        }
        url.host = self.host.clone();
        url.user = self.user.clone();
        url.set_resolved_path(&self.escaped_path(), &reference.escaped_path());
        url
    }

    fn set_resolved_path(&mut self, base: &str, reference: &str) {
        // Both are written escaped, so what they make can be read.
        self.path = Escaped::read(&resolve_path(base, reference), Part::Path).unwrap_or_default();
    }
}

/// The path `reference` means after `base`, without `.` and `..` (RFC 3986, 5.2.3 and 5.2.4).
fn resolve_path(base: &str, reference: &str) -> String {
    let full = match reference {
        "" => base.to_owned(),
        _ if reference.starts_with('/') => reference.to_owned(),
        _ => format!("{}{reference}", &base[..base.rfind('/').map_or(0, |slash| slash + 1)]),
    };
    if full.is_empty() {
        return full;
    }
    let mut path = String::from("/");
    let mut first = true;
    for segment in full.split('/') {
        match segment {
            "." => first = false,
            ".." => {
                path.truncate(path[1..].rfind('/').map_or(1, |slash| slash + 1));
                first = path.len() == 1;
            }
            _ => {
                if !first {
                    path.push('/');
                }
                path.push_str(segment);
                first = false;
            }
        }
    }
    if matches!(full.rsplit('/').next(), Some("." | "..")) {
        path.push('/');
    }
    // The first `/` was written for a path that may start with one itself.
    if path.starts_with("//") {
        path.remove(0);
    }
    path
}

impl Url {
    /// Writes the URL with `user` in the place of its user information.
    fn write(&self, f: &mut fmt::Formatter<'_>, user: Option<&str>) -> fmt::Result {
        if !self.scheme.is_empty() {
            write!(f, "{}:", self.scheme)?;
        }
        if self.opaque.is_empty() {
            self.write_hierarchy(f, user)?;
        } else {
            f.write_str(&self.opaque)?;
        }
        if let Some(query) = &self.query {
            write!(f, "?{query}")?;
        }
        if !self.fragment.decoded.is_empty() {
            write!(f, "#{}", self.fragment.write(Part::Fragment))?;
        }
        Ok(())
    }

    fn write_hierarchy(&self, f: &mut fmt::Formatter<'_>, user: Option<&str>) -> fmt::Result {
        let path = self.escaped_path();
        let has_host = !self.host.is_empty();
        if has_host || user.is_some() || !self.scheme.is_empty() && !self.no_authority && !path.is_empty() {
            f.write_str("//")?;
            if let Some(user) = user {
                write!(f, "{user}@")?;
            }
            f.write_str(&escape(&self.host, Part::Host))?;
        } else if self.no_authority && path.starts_with("//") {
            // Its first `/` is escaped, or the path would be read as a host.
            return write!(f, "%2F{}", &path[1..]);
        } else if self.scheme.is_empty() && first_segment(&path).contains(':') {
            // What stands before the colon would be read as a scheme (RFC 3986, 4.2).
            f.write_str("./")?;
        }
        if has_host && !path.is_empty() && !path.starts_with('/') {
            f.write_str("/")?;
        }
        f.write_str(&path)
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let user = self.user.as_ref().map(|user| {
            let name = escape(&user.name, Part::UserInfo);
            match &user.password {
                Some(password) => format!("{name}:{}", escape(password, Part::UserInfo)),
                None => name,
            }
        });
        self.write(f, user.as_deref())
    }
}

/// The URL as it is written, without the user name, password and query, any of which may be a credential.
impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut url = self.clone();
        url.query = url.query.map(|_| "…".to_owned());
        url.write(f, url.user.as_ref().map(|_| "…"))
    }
}

impl fmt::Debug for UserInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("…")
    }
}
