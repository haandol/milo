//! The retention of the Code Runtime's logs.

use async_trait::async_trait;
use aws_sdk_cloudwatchlogs::Client;
use awsconf::{ProvideErrorMetadata, SdkConfig};
use ctx::Ctx;

use crate::{Data, Failure, Properties, Step};

/// What the names of the log groups of every Code Runtime begin with.
const RUNTIMES: &str = "/aws/bedrock-agentcore/runtimes/";

/// The retention of the installation's Code Runtime logs. AgentCore writes them to
/// `/aws/bedrock-agentcore/runtimes/<runtime id>-<endpoint>`, creating the group on the first line with no retention. The
/// groups are the installation's own (named after its runtime, never shared). Deleting the installation, or replacing the
/// runtime, leaves them, as it leaves the Lambda logs.
pub(crate) struct RuntimeLogs(Client);

impl RuntimeLogs {
    pub(crate) fn new(config: &SdkConfig) -> RuntimeLogs {
        RuntimeLogs(Client::new(config))
    }
}

#[async_trait]
impl Step for RuntimeLogs {
    fn title(&self) -> &'static str {
        "Code Runtime log retention"
    }

    fn id(&self, logical_id: &str, _: &Properties) -> String {
        format!("runtime-logs-{logical_id}")
    }

    /// Creates the default endpoint's group when it is missing and keeps every group of the runtime for the retention the
    /// installation's other logs use.
    async fn ensure(&self, ctx: &Ctx, properties: &Properties) -> Result<Data, Failure> {
        const REFUSED: Failure = Failure::named("NotCodeRuntimeLogGroup");
        let (prefix, group) = (properties.text("prefix"), properties.text("defaultGroup"));
        let retention: i32 = properties.text("retentionInDays").parse().map_err(|_| REFUSED)?;
        if !prefix.starts_with(RUNTIMES) || !group.starts_with(prefix) {
            return Err(REFUSED);
        }
        match ctx.run(self.0.create_log_group().log_group_name(group).send()).await? {
            // The runtime may have logged already: its group is then kept below like any other of the runtime's groups.
            Err(error) if error.code() != Some("ResourceAlreadyExistsException") => return Err(error.into()),
            _ => {}
        }
        let mut kept = 0;
        let mut groups = self.0.describe_log_groups().log_group_name_prefix(prefix).into_paginator().items().send();
        while let Some(group) = ctx.run(groups.next()).await? {
            let group = group?;
            if group.retention_in_days.unwrap_or_default() != retention {
                let name = group.log_group_name.ok_or(Failure::named("Error"))?;
                let policy = self.0.put_retention_policy().log_group_name(name).retention_in_days(retention);
                ctx.run(policy.send()).await??;
            }
            kept += 1;
        }
        Ok(Data::from([("LogGroups", kept.to_string()), ("RetentionInDays", retention.to_string())]))
    }
}
