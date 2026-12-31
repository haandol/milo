//! The runtime worker that the runtime task starts for each round, probe and cached workspace removal. It talks to the
//! task only over the channel it inherits, as the descriptor `NODE_CHANNEL_FD` names or 3 when that is unset, takes no
//! arguments and reads nothing else from its environment. The first SIGTERM or SIGINT stops the work as a cancel order
//! does; a second one ends the worker at once.

use std::env::VarError;
use std::io;
use std::os::unix::net::UnixStream as StdStream;
use std::process::ExitCode;
use std::sync::Arc;

use base::{Result, err};
use ctx::{CancelGuard, Ctx};
use rt_process::{inherited, run_executable};
use rt_task::{CHANNEL_FD, CHANNEL_VARIABLE};
use signal_hook::low_level::emulate_default_handler;
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};

fn main() -> ExitCode {
    logging::hide_panic_messages();
    if run_executable(run()).is_err() { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

async fn run() -> Result<()> {
    let channel = channel()?;
    let (ctx, stop) = Ctx::background().with_cancel();
    let stop = Arc::new(stop);
    for kind in [SignalKind::terminate(), SignalKind::interrupt()] {
        cancel_on(kind, stop.clone())?;
    }
    rt_worker::serve(&ctx, channel).await;
    Ok(())
}

/// The channel this program was started with.
fn channel() -> Result<UnixStream> {
    let number = match std::env::var(CHANNEL_VARIABLE) {
        Ok(number) => number.parse()?,
        Err(VarError::NotPresent) => CHANNEL_FD,
        Err(error) => return Err(error.into()),
    };
    let channel = StdStream::from(inherited(number).ok_or_else(|| err!("no channel"))?);
    // Only a Unix socket has such an address.
    channel.local_addr()?;
    channel.set_nonblocking(true)?;
    Ok(UnixStream::from_std(channel)?)
}

/// Cancels the work on the first of these signals; the next one has its default effect.
fn cancel_on(kind: SignalKind, stop: Arc<CancelGuard>) -> io::Result<()> {
    let mut signals = signal(kind)?;
    tokio::spawn(async move {
        signals.recv().await;
        stop.cancel();
        signals.recv().await;
        let _ = emulate_default_handler(kind.as_raw_value());
    });
    Ok(())
}
