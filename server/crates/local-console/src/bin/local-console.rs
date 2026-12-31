//! `local-console serve --web <directory> [--listen <address>] [--api <loopback URL>]`; see [`local_console`].

use std::process::ExitCode;

use base::Result;
use logging::Log;
use tokio::signal::unix::{SignalKind, signal};

#[tokio::main]
async fn main() -> ExitCode {
    logging::hide_panic_messages();
    if let Err(error) = run().await {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<()> {
    let arguments: Vec<_> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let settings = local_console::parse(&arguments)?;
    let (mut interrupted, mut terminated) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    let stop = async {
        tokio::select! {
            _ = interrupted.recv() => {}
            _ = terminated.recv() => {}
        }
    };
    local_console::serve(settings, Log::new(std::io::stderr(), |name| std::env::var(name).ok()), stop).await
}
