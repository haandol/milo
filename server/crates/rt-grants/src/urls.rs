//! How the runtime reads the URLs of its grants and endpoints.

use uri::Url;

/// Reads an absolute URL with a host; None for anything else, which no grant or endpoint can name.
pub fn parse_absolute(text: &str) -> Option<Url> {
    let url = uri::parse(text).ok()?;
    (!url.scheme().is_empty() && !url.host().is_empty() && url.opaque().is_empty()).then_some(url)
}

/// Whether the URL is one of plain HTTP to the IPv4 or IPv6 loopback address, the only local address a test or
/// development assembly may name. Other spellings of loopback (`127.1`, a host name) do not count.
pub fn is_loopback_url(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.hostname().as_ref(), "127.0.0.1" | "::1")
}

/// The URL's origin as a browser writes it: scheme and host in lower case, and the port only when it is not the
/// scheme's default.
pub fn origin(url: &Url) -> String {
    let (scheme, host) = (url.scheme(), hostname(url));
    match (scheme, url.port()) {
        (_, "") | ("http", "80") | ("https", "443") => format!("{scheme}://{host}"),
        (_, port) => format!("{scheme}://{host}:{port}"),
    }
}

/// The URL's host as a browser names it: in lower case, an IPv6 address in brackets.
pub(crate) fn hostname(url: &Url) -> String {
    let host = url.hostname().to_lowercase();
    if host.contains(':') { format!("[{host}]") } else { host }
}

/// Whether the URL names a user or a password.
pub fn has_credentials(url: &Url) -> bool {
    url.user().is_some_and(|user| !user.name().is_empty() || user.password().is_some())
}
