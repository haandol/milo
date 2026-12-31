//! The operating Region's shared observability.

use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_cloudwatchlogs as cloudwatchlogs;
use aws_sdk_cloudwatchlogs::types::LogGroup;
use aws_sdk_cloudwatchomni as cloudwatchomni;
use aws_sdk_cloudwatchomni::types::IdentityProvider;
use aws_sdk_xray as xray;
use aws_sdk_xray::types::{IndexingRuleValueUpdate, ProbabilisticRuleValueUpdate, TraceSegmentDestination};
use awsconf::SdkConfig;
use ctx::Ctx;
use serde_json::json;
use tokio::time::Instant;

use crate::{Data, Failure, Properties, Step};

/// The log group of the spans of Transaction Search.
pub(crate) const SPANS: &str = "aws/spans";
const SPANS_RETENTION: i32 = 90;
/// How long the step waits for X-Ray to create the spans group once it turned Transaction Search on.
pub(crate) const SPANS_WAIT: Duration = Duration::from_secs(60);
/// The time between two looks at something the step waits for.
const POLL_EVERY: Duration = Duration::from_secs(5);
/// How long the step waits for what it needs when nothing limits its time.
const WAIT: Duration = Duration::from_secs(9 * 60);
/// What the waits leave of the step's time for the calls after them. The function ends half a minute after the waits.
const LAST_CALLS: Duration = Duration::from_secs(30).saturating_sub(crate::cloudformation::ANSWER_TIME);

/// The operating Region's shared observability, created only when missing. Transaction Search, its `aws/spans` log group and
/// the Omni domain and space are one per account and Region and may already serve other systems. An existing one is used as
/// it is: never owned, changed or deleted. Deleting the installation leaves every one in place, whoever created it.
pub(crate) struct Observability {
    logs: cloudwatchlogs::Client,
    traces: xray::Client,
    omni: cloudwatchomni::Client,
    region: String,
}

impl Observability {
    pub(crate) fn new(config: &SdkConfig) -> Observability {
        Observability {
            logs: cloudwatchlogs::Client::new(config),
            traces: xray::Client::new(config),
            omni: cloudwatchomni::Client::new(config),
            region: config.region().map(ToString::to_string).unwrap_or_default(),
        }
    }
}

#[async_trait]
impl Step for Observability {
    fn title(&self) -> &'static str {
        "Shared observability"
    }

    fn id(&self, logical_id: &str, _: &Properties) -> String {
        format!("shared-observability-{logical_id}")
    }

    /// Creates what is missing and reports what it found; it changes nothing that existed.
    async fn ensure(&self, ctx: &Ctx, properties: &Properties) -> Result<Data, Failure> {
        let now = Instant::now();
        let deadline = match ctx.deadline() {
            Some(end) => end.checked_sub(LAST_CALLS).unwrap_or(now),
            None => now + WAIT,
        };
        // Read before Transaction Search is turned on: a group that was there is someone else's.
        let existing = self.spans(ctx).await?;
        let enabled = self.enable_transaction_search(ctx, properties).await?;
        let created = existing.is_none() && enabled;
        let retention = match existing {
            Some(group) => group.retention_in_days.map_or("never".to_owned(), |days| days.to_string()),
            None if enabled => self.retain_spans(ctx, deadline.min(Instant::now() + SPANS_WAIT)).await?,
            None => "missing".to_owned(),
        };
        let mut data = self.space(ctx, properties, deadline).await?;
        data.insert("SpansCreated", created.to_string());
        data.insert("SpansRetentionInDays", retention);
        data.insert("TransactionSearchEnabled", enabled.to_string());
        Ok(data)
    }
}

impl Observability {
    async fn spans(&self, ctx: &Ctx) -> Result<Option<LogGroup>, Failure> {
        let found = ctx.run(self.logs.describe_log_groups().log_group_name_prefix(SPANS).send()).await??;
        let mut groups = found.log_groups.unwrap_or_default().into_iter();
        Ok(groups.find(|group| group.log_group_name() == Some(SPANS)))
    }

    /// Sets the retention of a spans group this installation caused and answers it: names under `aws/` are reserved, so
    /// X-Ray creates the group when Transaction Search is turned on, without an expiry. One that has not appeared by the
    /// deadline is reported as missing, which release verification refuses.
    async fn retain_spans(&self, ctx: &Ctx, deadline: Instant) -> Result<String, Failure> {
        while self.spans(ctx).await?.is_none() {
            if Instant::now() >= deadline {
                return Ok("missing".to_owned());
            }
            ctx.sleep(POLL_EVERY).await?;
        }
        let policy = self.logs.put_retention_policy().log_group_name(SPANS).retention_in_days(SPANS_RETENTION);
        ctx.run(policy.send()).await??;
        Ok(SPANS_RETENTION.to_string())
    }

    /// Turns Transaction Search on when it is off and answers whether it did.
    async fn enable_transaction_search(&self, ctx: &Ctx, properties: &Properties) -> Result<bool, Failure> {
        let current = ctx.run(self.traces.get_trace_segment_destination().send()).await??;
        let failed = current.status().is_some_and(|status| status.as_str() == "FAILED");
        if current.destination == Some(TraceSegmentDestination::CloudWatchLogs) && !failed {
            return Ok(false);
        }
        let policy = spans_policy(properties.text("partition"), &self.region, properties.text("account"));
        let policy = self.logs.put_resource_policy().policy_name("MiloTransactionSearch").policy_document(policy);
        ctx.run(policy.send()).await??;
        let destination = TraceSegmentDestination::CloudWatchLogs;
        ctx.run(self.traces.update_trace_segment_destination().destination(destination).send()).await??;
        let one_percent = ProbabilisticRuleValueUpdate::builder().desired_sampling_percentage(1.0).build();
        let rule = IndexingRuleValueUpdate::Probabilistic(one_percent.expect("it states its percentage"));
        ctx.run(self.traces.update_indexing_rule().name("Default").rule(rule).send()).await??;
        Ok(true)
    }

    /// Finds the Region's Omni domain and the account's space in it, creating each that is missing.
    async fn space(&self, ctx: &Ctx, properties: &Properties, deadline: Instant) -> Result<Data, Failure> {
        let (domain, domain_created) = match self.existing_domain(ctx).await? {
            Some(domain) => (domain, false),
            None => (self.new_domain(ctx, properties).await?, true),
        };
        until_active(ctx, deadline, || async {
            let read = ctx.run(self.omni.get_domain().domain_id(&domain).send()).await??;
            Ok(read.domain.map(|domain| domain.status.as_str().to_owned()))
        })
        .await?;
        let (space, space_created) = match self.existing_space(ctx, properties, &domain).await? {
            Some(space) => (space, false),
            None => (self.new_space(ctx, properties, &domain).await?, true),
        };
        until_active(ctx, deadline, || async {
            let read = ctx.run(self.omni.get_space().space_id(&space.id).send()).await??;
            Ok(read.space.map(|space| space.status.as_str().to_owned()))
        })
        .await?;
        Ok(Data::from([
            ("DomainId", domain),
            ("DomainCreated", domain_created.to_string()),
            ("SpaceId", space.id),
            ("SpaceName", space.name),
            ("SpaceArn", space.arn),
            ("SpaceCreated", space_created.to_string()),
        ]))
    }

    async fn existing_domain(&self, ctx: &Ctx) -> Result<Option<String>, Failure> {
        let mut domains = self.omni.list_domains().into_paginator().items().send();
        while let Some(domain) = ctx.run(domains.next()).await? {
            let domain = domain?;
            if domain.region() == Some(&self.region) && !domain.domain_id.is_empty() {
                return Ok(Some(domain.domain_id));
            }
        }
        Ok(None)
    }

    async fn new_domain(&self, ctx: &Ctx, properties: &Properties) -> Result<String, Failure> {
        let domain = self.omni.create_domain().name(properties.text("domainName"));
        let created = ctx.run(domain.identity_providers(IdentityProvider::Iam).send()).await??;
        // The SDK gives a domain that the answer leaves out, with an empty id.
        let id = created.domain.map(|domain| domain.domain_id).filter(|id| !id.is_empty());
        id.ok_or(Failure::named("MissingDomain"))
    }

    /// An account has one space per Region, so its existing one is used whatever its name; the domain of an organization
    /// also lists the spaces of other accounts.
    async fn existing_space(
        &self,
        ctx: &Ctx,
        properties: &Properties,
        domain: &str,
    ) -> Result<Option<Space>, Failure> {
        let account = properties.text("account");
        let mut spaces = self.omni.list_spaces().domain_id(domain).into_paginator().items().send();
        while let Some(space) = ctx.run(spaces.next()).await? {
            let space = space?;
            if space.region == self.region && space.owner_account_id == account && !space.space_id.is_empty() {
                return Ok(Some(Space { id: space.space_id, name: space.name, arn: space.space_arn }));
            }
        }
        Ok(None)
    }

    async fn new_space(&self, ctx: &Ctx, properties: &Properties, domain: &str) -> Result<Space, Failure> {
        let space = self
            .omni
            .create_space()
            .name(properties.text("spaceName"))
            .domain_id(domain)
            .data_access_role_arn(properties.text("dataAccessRoleArn"));
        let created = ctx.run(space.send()).await??.space.filter(|space| !space.space_id.is_empty());
        let created = created.ok_or(Failure::named("MissingSpace"))?;
        Ok(Space { id: created.space_id, name: created.name, arn: created.space_arn })
    }
}

/// The installation's space in Omni.
struct Space {
    id: String,
    name: String,
    arn: String,
}

/// Lets X-Ray of this account alone write spans; it is added only when this installation turns Transaction Search on.
fn spans_policy(partition: &str, region: &str, account: &str) -> String {
    let group = |name| format!("arn:{partition}:logs:{region}:{account}:log-group:{name}:*");
    json!({
        "Statement": [{
            "Action": "logs:PutLogEvents",
            "Condition": {
                "ArnLike": { "aws:SourceArn": format!("arn:{partition}:xray:{region}:{account}:*") },
                "StringEquals": { "aws:SourceAccount": account },
            },
            "Effect": "Allow",
            "Principal": { "Service": "xray.amazonaws.com" },
            "Resource": [group(SPANS), group("/aws/application-signals/data")],
            "Sid": "TransactionSearchXRayAccess",
        }],
        "Version": "2012-10-17",
    })
    .to_string()
}

/// Waits until the status that `read` answers is ACTIVE, at most until the deadline. One that never becomes active is not
/// waited for.
async fn until_active<R>(ctx: &Ctx, deadline: Instant, read: impl Fn() -> R) -> Result<(), Failure>
where
    R: Future<Output = Result<Option<String>, Failure>>,
{
    loop {
        let status = read().await?.unwrap_or_default();
        if status == "ACTIVE" {
            return Ok(());
        }
        let status = status.to_ascii_uppercase();
        if status.contains("FAIL") || status.contains("DELET") || Instant::now() > deadline {
            return Err(Failure::named("NotActive"));
        }
        ctx.sleep(POLL_EVERY).await?;
    }
}
