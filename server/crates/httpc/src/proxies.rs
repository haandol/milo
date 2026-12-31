//! The proxies the environment names: `HTTPS_PROXY` and `HTTP_PROXY` by the scheme of the request, and in `NO_PROXY` the
//! hosts that are reached without one.

use std::net::IpAddr;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::{HeaderValue, Uri};

#[derive(Clone, Default)]
pub struct Proxies {
    http: Option<Proxy>,
    https: Option<Proxy>,
    exceptions: Vec<Exception>,
}

/// A proxy: its address, how it is spoken to and who asks.
#[derive(Clone)]
pub struct Proxy {
    /// `http://host:port`, or `https://host:port` when it is reached over TLS.
    pub(crate) address: Uri,
    pub(crate) socks: bool,
    pub(crate) user: Option<(String, String)>,
}

/// Hosts that are reached without a proxy.
#[derive(Clone)]
enum Exception {
    All,
    Network {
        address: IpAddr,
        bits: u32,
    },
    Address {
        address: IpAddr,
        port: String,
    },
    /// The hosts whose names end with `suffix`, which starts with a dot, and with `itself` the name after the dot.
    Domain {
        suffix: String,
        itself: bool,
        port: String,
    },
}

impl Proxies {
    pub fn from_environment() -> Proxies {
        Proxies::read(|name| std::env::var(name).ok())
    }

    /// The proxies the variables `lookup` answers name; the upper-case name goes before the lower-case one, and an empty
    /// variable is none. A proxy that is no URL is left out.
    pub fn read(lookup: impl Fn(&str) -> Option<String>) -> Proxies {
        let first = |names: [&str; 2]| names.iter().filter_map(|name| lookup(name)).find(|value| !value.is_empty());
        let proxy = |names| first(names).and_then(|text| Proxy::parse(&text));
        Proxies {
            http: proxy(["HTTP_PROXY", "http_proxy"]),
            https: proxy(["HTTPS_PROXY", "https_proxy"]),
            exceptions: first(["NO_PROXY", "no_proxy"])
                .map(|list| list.split(',').filter_map(Exception::parse).collect())
                .unwrap_or_default(),
        }
    }

    /// The proxy a request for `target` goes through. The machine itself is always reached without one.
    pub fn of(&self, target: &Uri) -> Option<&Proxy> {
        let (proxy, port) = match target.scheme_str() {
            Some("https") => (self.https.as_ref()?, 443),
            Some("http") => (self.http.as_ref()?, 80),
            _ => return None,
        };
        let port = target.port_u16().unwrap_or(port).to_string();
        let host = target.host()?.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        let address = host.parse::<IpAddr>().ok().map(|address| address.to_canonical());
        if host == "localhost" || address.is_some_and(|address| address.is_loopback()) {
            return None;
        }
        let excepted = self.exceptions.iter().any(|exception| exception.holds(&host, address, &port));
        (!excepted).then_some(proxy)
    }
}

impl Proxy {
    /// Reads `scheme://user:password@host:port`; without a scheme it is an HTTP proxy.
    fn parse(text: &str) -> Option<Proxy> {
        let url = uri::parse(text)
            .ok()
            .filter(|url| !url.scheme().is_empty() && !url.host().is_empty())
            .or_else(|| uri::parse(&format!("http://{text}")).ok())?;
        let socks = matches!(url.scheme(), "socks5" | "socks5h");
        let (scheme, default_port) = match url.scheme() {
            "https" => ("https", "443"),
            _ if socks => ("http", "1080"),
            _ => ("http", "80"),
        };
        let host = match url.hostname() {
            address if address.contains(':') => format!("[{address}]"),
            name => name.into_owned(),
        };
        let port = Some(url.port()).filter(|port| !port.is_empty()).unwrap_or(default_port);
        Some(Proxy {
            address: format!("{scheme}://{host}:{port}/").parse().ok()?,
            socks,
            user: url.user().map(|user| {
                (
                    user.name().into_owned(),
                    user.password().map(|password| password.into_owned()).unwrap_or_default(),
                )
            }),
        })
    }

    /// Whether the proxy is sent the requests for `target` itself, as an HTTP proxy is for a plain `http` URL. Otherwise it
    /// opens a stream to the server and passes the bytes on.
    pub(crate) fn forwards(&self, target: &Uri) -> bool {
        !self.socks && target.scheme_str() == Some("http")
    }

    /// The `Proxy-Authorization` header that states who asks.
    pub(crate) fn authorization(&self) -> Option<HeaderValue> {
        let (name, password) = self.user.as_ref()?;
        let credential = format!("Basic {}", BASE64_STANDARD.encode(format!("{name}:{password}")));
        let mut value = HeaderValue::from_str(&credential).ok()?;
        value.set_sensitive(true);
        Some(value)
    }
}

impl Exception {
    /// Reads `*`, an address, a network such as `10.0.0.0/8`, or a domain; an address and a domain with a port if only
    /// that one is meant. `example.com` means the host and those below it, `.example.com` and `*.example.com` only those
    /// below.
    fn parse(entry: &str) -> Option<Exception> {
        let entry = entry.trim().to_ascii_lowercase();
        if entry == "*" {
            return Some(Exception::All);
        }
        if let Some((address, bits)) = entry.split_once('/')
            && let (Ok(address), Ok(bits)) = (address.parse::<IpAddr>(), bits.parse::<u32>())
            && bits <= if address.is_ipv4() { 32 } else { 128 }
        {
            return Some(Exception::Network { address, bits });
        }
        let (host, port) = split_port(&entry);
        let port = port.to_owned();
        if let Ok(address) = host.parse::<IpAddr>() {
            return Some(Exception::Address { address: address.to_canonical(), port });
        }
        let host = host.strip_prefix('*').filter(|rest| rest.starts_with('.')).unwrap_or(host);
        match host.strip_prefix('.') {
            _ if host.is_empty() => None,
            Some(_) => Some(Exception::Domain { suffix: host.to_owned(), itself: false, port }),
            None => Some(Exception::Domain { suffix: format!(".{host}"), itself: true, port }),
        }
    }

    fn holds(&self, host: &str, address: Option<IpAddr>, port: &str) -> bool {
        let is_port = |stated: &str| stated.is_empty() || stated == port;
        match self {
            Exception::All => true,
            Exception::Network { address: network, bits } => {
                address.is_some_and(|address| in_network(address, *network, *bits))
            }
            Exception::Address { address: stated, port } => address == Some(*stated) && is_port(port),
            Exception::Domain { suffix, itself, port } => {
                address.is_none() && (host.ends_with(suffix) || *itself && host == &suffix[1..]) && is_port(port)
            }
        }
    }
}

/// `host:port` or `[address]:port`, or a host without a port. An IPv6 address has one only behind its brackets.
fn split_port(entry: &str) -> (&str, &str) {
    if let Some(parts) = entry.strip_prefix('[').and_then(|rest| rest.split_once("]:")) {
        return parts;
    }
    entry.split_once(':').filter(|(_, port)| !port.contains(':')).unwrap_or((entry, ""))
}

fn in_network(address: IpAddr, network: IpAddr, bits: u32) -> bool {
    match (address, network) {
        (IpAddr::V4(address), IpAddr::V4(network)) => {
            let unlike = address.to_bits() ^ network.to_bits();
            unlike.leading_zeros() >= bits
        }
        (IpAddr::V6(address), IpAddr::V6(network)) => {
            let unlike = address.to_bits() ^ network.to_bits();
            unlike.leading_zeros() >= bits
        }
        _ => false,
    }
}
