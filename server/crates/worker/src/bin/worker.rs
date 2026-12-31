//! `worker`; see [`worker`]. Its settings are the leased controller's (see the crate `milo-config`).

use std::process::ExitCode;

use base::{Result, bail};
use control::Worker;
use ctx::Ctx;
use persistence::Environment;
use worker::Failure;

fn main() -> ExitCode {
    let ended = program::run(async {
        let stopped = program::stopped().map_err(|_| Failure::NotStarted)?;
        worker::run(start(), stopped).await
    });
    if let Err(failure) = ended {
        eprintln!("{failure}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn start() -> Result<Worker> {
    if lambda::is_function() {
        bail!("nothing resident runs in Lambda");
    }
    Worker::start(&Ctx::background(), &Environment::of_process()).await
}
