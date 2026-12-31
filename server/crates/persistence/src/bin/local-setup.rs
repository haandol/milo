//! Prepares the development stores for `bun run local:up`: creates the canonical table and the job artifacts bucket, with
//! versions, on the development endpoints and keeps what exists. An installation's are made by its deployment, so a
//! production environment is refused. The settings are the API's (see [`persistence`]).

use std::process::ExitCode;

use base::Result;
use ctx::Ctx;
use persistence::{Environment, initialize_local, load};

#[tokio::main]
async fn main() -> ExitCode {
    logging::hide_panic_messages();
    if let Err(error) = run().await {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    println!("The canonical table and the versioned private object bucket are ready.");
    ExitCode::SUCCESS
}

async fn run() -> Result<()> {
    let ctx = &Ctx::background();
    initialize_local(ctx, &load(ctx, &Environment::of_process()).await?).await
}
