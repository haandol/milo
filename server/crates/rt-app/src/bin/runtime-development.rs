//! The explicit development assembly of the AgentCore work runtime, for Compose: many isolated sessions behind one
//! bearer-authenticated listener on port 8080, with a local object store and either a Responses key from a secret file or
//! Bedrock as in production. It starts only with `MILO_RUNTIME_MODE=development`; the production executable has no switch
//! into this mode.

use std::process::ExitCode;

use base::Result;
use rt_app::{DevelopmentSettings, close_on_signal, start_development};
use rt_process::run_executable;

fn main() -> ExitCode {
    logging::hide_panic_messages();
    if run_executable(run()).is_err() {
        // The cause stays out of the log: it may carry a secret file's or the environment's detail.
        eprintln!("Development runtime startup failed.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<()> {
    let settings = DevelopmentSettings::read(|name| std::env::var(name).ok())?;
    close_on_signal(start_development(settings).await?).await
}
