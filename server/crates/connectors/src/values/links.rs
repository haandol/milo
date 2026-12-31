use std::fmt;

use base::Result;
use domain::Code;
use jsjson::Value;
use uri::Url;

/// A text that is not an absolute URL. It is no public failure, so it reaches people only as an internal error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotAbsoluteUrl;

impl fmt::Display for NotAbsoluteUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not an absolute URL")
    }
}

impl std::error::Error for NotAbsoluteUrl {}

/// Keeps a provider link as data: only an https URL without credentials is accepted, in its normalized form, so no
/// executable or credential-bearing URL reaches a browser's anchor (`provider_unavailable`).
pub fn provider_url(value: &Value) -> Result<String> {
    let url = value.as_js().and_then(|text| parse_web_url(&text.well_formed()).ok());
    let url = url.filter(|url| url.scheme() == "https" && url.user().is_none());
    Ok(href(&url.ok_or(Code::ProviderUnavailable)?))
}

/// Reads an absolute URL with a host, trimming surrounding white space as a browser does and lowering the case of the
/// scheme and host.
pub fn parse_web_url(text: &str) -> Result<Url, NotAbsoluteUrl> {
    let text = text.trim_matches([' ', '\t', '\n', '\r', '\u{c}']);
    let mut url = uri::parse(text).map_err(|_| NotAbsoluteUrl)?;
    if url.scheme().is_empty() || url.host().is_empty() || !url.opaque().is_empty() {
        return Err(NotAbsoluteUrl);
    }
    let host = url.host().to_lowercase();
    url.set_host(&host);
    Ok(url)
}

/// The URL's origin: its scheme and host, without the scheme's default port.
pub fn origin(url: &Url) -> String {
    format!("{}://{}", url.scheme(), host(url))
}

/// The URL in its normal form: dot segments removed, the default port left out and an empty path written as `/`.
pub fn href(url: &Url) -> String {
    // Resolving an empty reference removes the `.` and `..` segments.
    let mut normal = url.resolve_reference(&Url::default());
    normal.set_host(&host(url));
    if normal.path().is_empty() {
        normal.set_path("/");
    }
    normal.to_string()
}

/// The host with its port, unless that is the scheme's default one.
fn host(url: &Url) -> String {
    let mut host = url.host().into_owned();
    if matches!((url.scheme(), url.port()), ("https", "443") | ("http", "80")) {
        host.truncate(host.len() - url.port().len() - 1);
    }
    host
}
