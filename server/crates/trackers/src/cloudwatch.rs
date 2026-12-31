//! CloudWatch alarms: polled through the AWS SDK and taken in as work. They are no tickets, so nothing reads them again or
//! writes back.

use std::sync::LazyLock;

use async_trait::async_trait;
use aws_sdk_cloudwatch::Client;
use aws_sdk_cloudwatch::config::SharedHttpClient;
use aws_sdk_cloudwatch::primitives::DateTime;
use aws_sdk_cloudwatch::types::{AlarmType, StateValue};
use awsconf::{Credentials, SharedCredentialsProvider};
use base::{Result, err};
use connectors::providerhttp::bounded;
use connectors::values::parse_web_url;
use cruntime::EventKind;
use cstore::{EventConnection, EventProvider};
use ctx::Ctx;
use domain::{Code, fail};
use events::{Adapter, Capabilities, Credential, PolledPage, Poller, TicketEvent};
use jsjson::{JsStr, Object};
use regex::Regex;

use crate::tracker::normalized;

/// The token of a connection that uses the server's own credentials.
const AMBIENT: &str = "ambient";

/// The adapter for CloudWatch alarms.
pub struct Cloudwatch {
    http_client: SharedHttpClient,
    /// The server's own credentials; None reads them from the environment.
    ambient: Option<SharedCredentialsProvider>,
}

impl Default for Cloudwatch {
    /// The adapter with the environment's proxies and credentials.
    fn default() -> Cloudwatch {
        Cloudwatch { http_client: awsconf::environment_http_client(), ambient: None }
    }
}

impl Cloudwatch {
    #[doc(hidden)]
    pub fn with(http_client: SharedHttpClient, ambient: SharedCredentialsProvider) -> Cloudwatch {
        Cloudwatch { http_client, ambient: Some(ambient) }
    }

    async fn credentials(&self, region: &str, token: &str) -> Result<SharedCredentialsProvider> {
        if token != AMBIENT {
            return Ok(SharedCredentialsProvider::new(access_key(token)?));
        }
        if let Some(ambient) = &self.ambient {
            return Ok(ambient.clone());
        }
        let environment = awsconf::load(Some(region)).await;
        Ok(environment.credentials_provider().ok_or(Code::ProviderUnavailable)?)
    }
}

/// The access key in a connection's token: a JSON object of an `accessKeyId`, a `secretAccessKey` and, for a session, its
/// `sessionToken`, and nothing else. Another token is an error of no public category.
fn access_key(token: &str) -> Result<Credentials> {
    let parsed = jsjson::parse(token).unwrap_or_default();
    let key = parsed.as_object().filter(|key| is_access_key(key));
    let key = key.ok_or_else(|| err!("the credential is not an access key"))?;
    let part = |name: &str| Some(key.text(name)).filter(|text| !text.is_empty());
    let (Some(id), Some(secret)) = (part("accessKeyId"), part("secretAccessKey")) else {
        return fail(Code::ProviderUnavailable);
    };
    Ok(Credentials::new(id, secret, part("sessionToken"), None, "connection"))
}

fn is_access_key(key: &Object) -> bool {
    let is_part = |name: &JsStr| *name == "accessKeyId" || *name == "secretAccessKey" || *name == "sessionToken";
    key.has("accessKeyId")
        && key.has("secretAccessKey")
        && key.iter().all(|(name, value)| is_part(name) && value.as_js().is_some())
}

/// What an event takes of an alarm, metric or composite.
struct Alarm<'a> {
    arn: Option<&'a str>,
    name: Option<&'a str>,
    state: Option<&'a StateValue>,
    transitioned: Option<&'a DateTime>,
    reason: Option<&'a str>,
}

impl Alarm<'_> {
    /// The event of the alarm's state; None for a state that is neither ALARM nor OK. Its time and revision are the state
    /// transition's, so an update of the reason alone is the same logical event.
    fn event(&self) -> Result<Option<TicketEvent>> {
        let kind = match self.state {
            Some(StateValue::Alarm) => EventKind::Alarm,
            Some(StateValue::Ok) => EventKind::Recovered,
            _ => return Ok(None),
        };
        let transitioned = self.transitioned.ok_or(Code::ProviderUnavailable)?;
        let event = normalized(TicketEvent {
            object_id: self.arn.unwrap_or_default().to_owned(),
            occurred_at: transitioned.to_millis().map_err(|_| Code::ProviderUnavailable)? as f64,
            title: self.name.unwrap_or_default().to_owned(),
            body: self.reason.unwrap_or_default().to_owned(),
            ..TicketEvent::new(kind)
        });
        Ok(Some(event.map_err(|_| Code::ProviderUnavailable)?))
    }
}

impl Adapter for Cloudwatch {
    fn provider(&self) -> EventProvider {
        EventProvider::Cloudwatch
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { creatable: true, intake: true, poll: true, ..Capabilities::default() }
    }

    fn poller(&self) -> Option<&dyn Poller> {
        Some(self)
    }
}

#[async_trait]
impl Poller for Cloudwatch {
    /// Every alarm whose name begins with the connection's scope and whose state is ALARM (an `alarm` event) or OK
    /// (`recovered`), read to the last page. Any failure of a call is `provider_unavailable`.
    async fn poll(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        _: Option<&str>,
    ) -> Result<PolledPage> {
        static HOST: LazyLock<Regex> =
            LazyLock::new(|| js::ascii_pattern(r"^monitoring\.([a-z0-9-]+)\.amazonaws\.com(?:\.cn)?$"));
        let origin = parse_web_url(&connection.origin)?;
        let host = origin.hostname();
        let region = HOST.captures(&host).and_then(|host| host.get(1)).ok_or(Code::InvalidInput)?.as_str();
        let credentials = self.credentials(region, &credential.token).await?;
        let client = Client::new(&awsconf::with_credentials(region, credentials, self.http_client.clone()));

        let mut events = Vec::new();
        let mut token = None;
        loop {
            let request = client
                .describe_alarms()
                .alarm_name_prefix(&connection.scope)
                .alarm_types(AlarmType::MetricAlarm)
                .alarm_types(AlarmType::CompositeAlarm)
                .max_records(100)
                .set_next_token(token);
            let answer = bounded(ctx).run(request.send()).await.ok().and_then(|answer| answer.ok());
            let page = answer.ok_or(Code::ProviderUnavailable)?;
            let metric = page.metric_alarms().iter().map(|alarm| Alarm {
                arn: alarm.alarm_arn(),
                name: alarm.alarm_name(),
                state: alarm.state_value(),
                transitioned: alarm.state_transitioned_timestamp(),
                reason: alarm.state_reason(),
            });
            let composite = page.composite_alarms().iter().map(|alarm| Alarm {
                arn: alarm.alarm_arn(),
                name: alarm.alarm_name(),
                state: alarm.state_value(),
                transitioned: alarm.state_transitioned_timestamp(),
                reason: alarm.state_reason(),
            });
            for alarm in metric.chain(composite) {
                events.extend(alarm.event()?);
            }
            token = page.next_token().filter(|token| !token.is_empty()).map(str::to_owned);
            if token.is_none() {
                return Ok(PolledPage { events, ..PolledPage::default() });
            }
        }
    }
}
