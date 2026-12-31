use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use base::{Result, bail, err};
use http::uri::Authority;

const USAGE: &str = "usage: local-console serve --web <directory> [--listen <address>] [--api <loopback URL>]";

/// What `serve` was asked to serve.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The host and the port to serve on.
    pub listen: String,
    /// The directory of the built screen.
    pub web: PathBuf,
    /// The API's host and port, on loopback.
    pub api: Authority,
}

/// Reads the arguments of the command, without its name.
pub fn parse(arguments: &[impl AsRef<str>]) -> Result<Settings> {
    let stated = stated(arguments.iter().map(AsRef::as_ref)).filter(|stated| !stated.web.is_empty());
    let Stated { listen, web, api } = stated.ok_or_else(|| err!("{USAGE}"))?;
    if !is_address(listen) {
        bail!("the listen address is no host and port");
    }
    Ok(Settings { listen: listen.to_owned(), web: web.into(), api: loopback_api(api)? })
}

/// The options as they were given, or their defaults.
struct Stated<'a> {
    listen: &'a str,
    web: &'a str,
    api: &'a str,
}

/// Reads `serve` and options of the forms `--name value` and `--name=value`, with one dash or two; None when anything else
/// was given.
fn stated<'a>(mut arguments: impl Iterator<Item = &'a str>) -> Option<Stated<'a>> {
    let mut stated = Stated { listen: "127.0.0.1:4311", web: "", api: "http://127.0.0.1:4310" };
    if arguments.next()? != "serve" {
        return None;
    }
    while let Some(argument) = arguments.next() {
        let option = argument.strip_prefix("--").or(argument.strip_prefix('-'))?;
        let (name, value) = match option.split_once('=') {
            Some(both) => both,
            None => (option, arguments.next()?),
        };
        match name {
            "listen" => stated.listen = value,
            "web" => stated.web = value,
            "api" => stated.api = value,
            _ => return None,
        }
    }
    Some(stated)
}

/// Whether the text names both a host and a port: a port alone would be open on every interface without saying so.
fn is_address(text: &str) -> bool {
    text.parse::<SocketAddr>().is_ok()
        || text.split_once(':').is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
}

/// The API's host and port when its URL is a plain http origin on loopback.
fn loopback_api(text: &str) -> Result<Authority> {
    let no_origin = || err!("the API is no plain http origin");
    let url = uri::parse(text).map_err(|_| no_origin())?;
    if url.scheme() != "http"
        || url.user().is_some()
        || !url.raw_query().is_empty()
        || !url.fragment().is_empty()
        || !matches!(&*url.path(), "" | "/")
    {
        return Err(no_origin());
    }
    let host = url.hostname();
    if host != "localhost" && !host.parse::<IpAddr>().is_ok_and(|address| address.to_canonical().is_loopback()) {
        bail!("the API must be on loopback");
    }
    httpc::target(&url).ok().and_then(|target| target.into_parts().authority).ok_or_else(no_origin)
}
