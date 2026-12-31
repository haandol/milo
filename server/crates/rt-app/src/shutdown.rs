//! How a runtime's process ends.

use std::io;
use std::time::Duration;

use base::Result;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::low_level::emulate_default_handler;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::Server;

/// How long a shutdown may take before the process exits with a failure.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(30);

/// Serves until the first SIGTERM or SIGINT and then closes the server as [`shut_down`] does. A shutdown that did not
/// end within thirty seconds exits the process with status 1, and a second signal meanwhile ends the process as the
/// signal does by default.
pub async fn close_on_signal(server: Server) -> Result<()> {
    let mut signals = Signals::listen()?;
    signals.next().await;
    tokio::spawn(async move {
        let second = signals.next().await;
        // The first process of a container gets only the signals it handles.
        if std::process::id() != 1 {
            let _ = emulate_default_handler(second);
        }
    });
    if !shut_down(&server, SHUTDOWN_LIMIT).await {
        std::process::exit(1);
    }
    Ok(())
}

/// Closes the service, whose work stops while the server still answers, and then the server. Answers whether that ended
/// within the limit.
#[doc(hidden)]
pub async fn shut_down(server: &Server, limit: Duration) -> bool {
    let closing = async {
        server.service().close().await;
        server.close().await;
    };
    // Past the limit the process ends, and with it everything the closing left open.
    tokio::time::timeout(limit, closing).await.is_ok()
}

struct Signals {
    terminate: Signal,
    interrupt: Signal,
}

impl Signals {
    fn listen() -> io::Result<Signals> {
        Ok(Signals { terminate: signal(SignalKind::terminate())?, interrupt: signal(SignalKind::interrupt())? })
    }

    /// Waits for one of the signals and answers which it is.
    async fn next(&mut self) -> i32 {
        tokio::select! {
            _ = self.terminate.recv() => SIGTERM,
            _ = self.interrupt.recv() => SIGINT,
        }
    }
}
