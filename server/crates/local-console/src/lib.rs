//! The local installation's address, where the API runs in a container that joins this one's network namespace. It serves
//! the user's own screen, the files of a directory, and sends /health, /api and every path under /api/ to the API, so the
//! browser reaches both on one origin as it does through the deployment's distribution. Milo ships no screen: while the
//! directory is empty only the API answers.
//!
//! The API must be on this host's loopback, so this listener is the only way to it. The listener itself is on loopback
//! unless it is told otherwise, which a container that publishes its port on the machine's loopback has to do. It is then
//! open to every network the container is on, the Code Runtime's included, so the API's own authentication, not the
//! network, is what guards it.
//!
//! It is a development helper, not a product entry point; its log holds addresses only.

mod proxy;
mod settings;

use std::path::Path;
use std::sync::Arc;

use base::{Result, ResultExt};
use http::uri::Authority;
use httpapp::Console;
use logging::Log;

pub use settings::{Settings, parse};

/// The screen of the directory before the API at that address.
pub fn console(web: &Path, api: Authority, log: Log) -> Console {
    Console::new(Arc::new(proxy::Proxy::new(api, log)), web)
}

/// Serves until `stop` is over.
pub async fn serve(settings: Settings, log: Log, stop: impl Future<Output = ()>) -> Result<()> {
    let Settings { listen, web, api } = settings;
    let listener = httpapp::local::listen(&listen).await;
    let listener = listener.with_context(|| format!("the console cannot listen on {listen}"))?;
    log.info("milo_console_listening", &[("address", &listen), ("api", api.as_str())]);
    httpapp::local::serve(listener, Arc::new(console(&web, api, log)), stop).await;
    Ok(())
}
