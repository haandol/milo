use base::{Result, bail, err};
use ctx::Ctx;
use logging::Log;
use persistence::Environment;

use crate::Assembled;

const USAGE: &str = "usage: api [--listen <address>]";

/// The address to serve on: `--listen`, with one dash or two, else `MILO_API_LISTEN`, else a port of loopback.
pub fn listen_address(arguments: &[String], environment: &Environment) -> Result<String> {
    let mut listen = environment.or("MILO_API_LISTEN", "127.0.0.1:4320");
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let option = argument.strip_prefix("--").or(argument.strip_prefix('-'));
        listen = match option.and_then(|option| option.strip_prefix("listen")) {
            Some("") => arguments.next().ok_or_else(|| err!("{USAGE}"))?,
            Some(value) if value.starts_with('=') => &value[1..],
            _ => bail!("{USAGE}"),
        };
    }
    Ok(listen.to_owned())
}

/// Serves the API of the environment on the address until `ctx` ends, and then waits for the requests that are being served
/// and for the executions they started.
pub async fn serve(ctx: &Ctx, environment: &Environment, listen: &str, log: &Log) -> Result<()> {
    let assembled = Assembled::load(ctx, environment).await?;
    let served = answer(ctx, &assembled, listen, log).await;
    let _ = assembled.platform.close(&ctx.without_cancel()).await;
    served
}

async fn answer(ctx: &Ctx, assembled: &Assembled, listen: &str, log: &Log) -> Result<()> {
    check_listener(listen, &assembled.platform.public_url)?;
    let listener = httpapp::local::listen(listen).await?;
    // What it listens on, which port 0 leaves to the system.
    let address = listener.local_addr()?.to_string();
    log.info("milo_api_listening", &[("address", &address)]);
    let stop = async {
        ctx.done().await;
    };
    httpapp::local::serve(listener, assembled.app.clone(), stop).await;
    Ok(())
}

/// Refuses an address that other machines reach unless the installation's own address is https, as a production one's always
/// is: the API is then behind what ends the encryption.
pub(crate) fn check_listener(listen: &str, public_url: &str) -> Result<()> {
    if !is_loopback(listen)? && uri::parse(public_url)?.scheme() != "https" {
        bail!("a public listener requires an HTTPS public URL");
    }
    Ok(())
}

/// Whether only this machine reaches the address, `host:port` with an IPv6 host in brackets. A host that is left out is
/// every interface.
fn is_loopback(address: &str) -> Result<bool> {
    let no_address = || err!("the listen address is no host and port");
    let (host, _) = address.rsplit_once(':').ok_or_else(no_address)?;
    let host = match host.strip_prefix('[') {
        Some(host) => host.strip_suffix(']').ok_or_else(no_address)?,
        None if host.contains(':') => return Err(no_address()),
        None => host,
    };
    Ok(matches!(host, "127.0.0.1" | "localhost" | "::1"))
}
