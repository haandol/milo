//! One step a deployment runs as a CloudFormation custom resource: `MILO_DEPLOY_STEP` names it (see [`deploystep::step`]).
//! It runs only in Lambda, on the Region of the function.

use std::process::ExitCode;

use httpc::{HttpClient, Options};
use logging::Log;

#[tokio::main]
async fn main() -> ExitCode {
    logging::hide_panic_messages();
    let log = Log::new(std::io::stderr(), |name| std::env::var(name).ok());
    let name = std::env::var("MILO_DEPLOY_STEP").unwrap_or_default();
    let Some(step) = deploystep::step(&name, &awsconf::load(None).await) else {
        log.error("milo_deploy_step_unknown", &[("step", &name)]);
        return ExitCode::FAILURE;
    };
    let client = HttpClient::new(Options { environment_proxies: true, gzip: false });
    let ended = lambda::run(async |ctx, event| deploystep::handle(&*step, &client, &log, ctx, event).await).await;
    if ended.is_err() {
        log.error("milo_deploy_step_stopped", &[]);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
