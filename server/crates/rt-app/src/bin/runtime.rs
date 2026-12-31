//! The production AgentCore work runtime. It reads its settings from the environment (`MILO_MODEL`, `AWS_REGION` or
//! `AWS_DEFAULT_REGION`, `MILO_JOB_S3_ORIGIN`, `MILO_WORKSPACE_CACHE` and `MILO_RUNTIME_WORKER`), serves AgentCore on port
//! 8080 and closes the runtime on SIGTERM or SIGINT. It has no switch into the development assembly and accepts no model
//! key.

use std::process::ExitCode;

use base::Result;
use rt_app::{ProductionSettings, close_on_signal, start_production};
use rt_process::run_executable;

fn main() -> ExitCode {
    logging::hide_panic_messages();
    if run_executable(run()).is_err() {
        // The cause stays out of the log: it may carry a provider's or the environment's detail.
        eprintln!("AgentCore runtime startup failed.");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run() -> Result<()> {
    let settings = ProductionSettings::read(|name| std::env::var(name).ok())?;
    close_on_signal(start_production(settings).await?).await
}
