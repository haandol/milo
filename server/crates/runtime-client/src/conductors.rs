//! The conductors as executions of a Step Functions state machine.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_sfn::Client;
use aws_sdk_sfn::operation::list_executions::ListExecutionsOutput;
use aws_sdk_sfn::types::ExecutionStatus;
use awsconf::{ProvideErrorMetadata, SdkConfig};
use base::{Error, Result};
use ctx::Ctx;
use jsjson::obj;
use ports::ConductorPort;

/// How many pages of running conductors one pass reads; when there are more, which ones run cannot be established now.
const PAGES: usize = 20;

const PAGE_SIZE: i32 = 1000;

/// How long each call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Conductors as executions of one Step Functions Standard state machine, each named by its conductor's identity:
/// starting a name again starts nothing new, and the running names are the live conductors.
pub struct StepFunctionsConductors {
    client: Client,
    state_machine_arn: String,
}

impl StepFunctionsConductors {
    pub fn new(config: &SdkConfig, state_machine_arn: impl Into<String>) -> StepFunctionsConductors {
        StepFunctionsConductors { client: Client::new(config), state_machine_arn: state_machine_arn.into() }
    }

    async fn page(&self, ctx: &Ctx, token: Option<String>) -> Result<ListExecutionsOutput> {
        let request = self
            .client
            .list_executions()
            .state_machine_arn(&self.state_machine_arn)
            .status_filter(ExecutionStatus::Running)
            .max_results(PAGE_SIZE)
            .set_next_token(token);
        ctx.with_timeout(CALL_TIMEOUT).run(request.send()).await?.map_err(Error::new)
    }
}

#[async_trait]
impl ConductorPort for StepFunctionsConductors {
    /// The run and the conductor are the execution's only input. An execution of the name that exists already, running or
    /// ended, is the conductor started before.
    async fn start(&self, ctx: &Ctx, run_id: &str, conductor: &str) -> Result<()> {
        // The same conductor always gets the same input, by which a repeated start is recognised as the same one.
        let input = obj! { "runId" => run_id, "conductor" => conductor, "loop" => 0 };
        let request = self
            .client
            .start_execution()
            .state_machine_arn(&self.state_machine_arn)
            .name(conductor)
            .input(input.to_json());
        match ctx.with_timeout(CALL_TIMEOUT).run(request.send()).await? {
            Err(error) if error.code() != Some("ExecutionAlreadyExists") => Err(Error::new(error)),
            _ => Ok(()),
        }
    }

    async fn live(&self, ctx: &Ctx) -> Result<Option<HashSet<String>>> {
        let mut names = HashSet::new();
        let mut token = None;
        for _ in 0..PAGES {
            let page = self.page(ctx, token).await?;
            let running = page.executions.into_iter().map(|execution| execution.name);
            names.extend(running.filter(|name| !name.is_empty()));
            token = page.next_token.filter(|token| !token.is_empty());
            if token.is_none() {
                return Ok(Some(names));
            }
        }
        Ok(None)
    }
}
