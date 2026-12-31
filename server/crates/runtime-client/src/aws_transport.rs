//! The transport to a Code Runtime on AgentCore.

use std::error::Error as StdError;

use async_trait::async_trait;
use aws_sdk_bedrockagentcore::Client;
use aws_sdk_bedrockagentcore::error::SdkError;
use aws_sdk_bedrockagentcore::primitives::Blob;
use awsconf::{ProvideErrorMetadata, SdkConfig};
use base::{Error, Result};
use cruntime::RuntimeControl;
use ctx::Ctx;
use domain::{Code, ensure};
use http_body_util::BodyExt;
use httpc::Body;
use jsjson::Value;
use sha2::{Digest, Sha256};

use crate::discovery::runtime_region;
use crate::protocol::{self, STOP_TIMEOUT};
use crate::transport::{Reply, Target, Transport};

/// Calls a Code Runtime on AgentCore. A control may change the runtime, so each call is made once and never repeated.
pub struct AwsTransport {
    client: Client,
    target: Target,
}

/// A call that did not answer what it should have, with the category the provider gave it.
struct Failed {
    provider_code: Option<String>,
    error: Error,
}

impl From<Error> for Failed {
    fn from(error: Error) -> Failed {
        Failed { provider_code: None, error }
    }
}

impl From<Code> for Failed {
    fn from(code: Code) -> Failed {
        code.error().into()
    }
}

impl<E, R> From<SdkError<E, R>> for Failed
where
    SdkError<E, R>: ProvideErrorMetadata + StdError + Send + Sync + 'static,
{
    fn from(error: SdkError<E, R>) -> Failed {
        Failed { provider_code: error.code().map(str::to_owned), error: Error::new(error) }
    }
}

impl AwsTransport {
    /// The transport of the target, which must name an AgentCore runtime, a qualifier and an image revision
    /// (`not_ready` otherwise).
    pub fn new(target: Target, config: &SdkConfig) -> Result<AwsTransport> {
        let is_complete = runtime_region(&target.arn).is_some()
            && !target.qualifier.is_empty()
            && protocol::is_revision(&target.revision);
        ensure(is_complete, Code::NotReady)?;
        Ok(AwsTransport { client: Client::new(&awsconf::with_attempts(config, 1)), target })
    }

    async fn exchange(
        &self,
        ctx: &Ctx,
        session: &str,
        control: &RuntimeControl,
        body: String,
    ) -> Result<Reply, Failed> {
        let request = self
            .client
            .invoke_agent_runtime()
            .agent_runtime_arn(&self.target.arn)
            .qualifier(&self.target.qualifier)
            .runtime_session_id(session)
            .content_type("application/json")
            .accept("application/json")
            .payload(Blob::new(body));
        let answer = protocol::wait(ctx, request.send()).await??;
        ensure(answer.runtime_session_id().is_none_or(|answered| answered == session), Code::Conflict)?;
        ensure(protocol::is_json(answer.content_type()), Code::ProviderUnavailable)?;
        // An answer that is no failure is a success, whether or not it states its status.
        let status = answer.status_code().map_or(200, |status| u16::try_from(status).unwrap_or_default());
        let body = answer.response.into_inner().map_err(|_| base::err!("the answer broke off"));
        let body = protocol::read_json(ctx, Body::new(body)).await?;
        Ok(protocol::reply(session, control, status, &body)?)
    }

    async fn ask_to_stop(&self, ctx: &Ctx, session: &str, stopped_use: Option<&str>) -> Result<(), Failed> {
        let request = self
            .client
            .stop_runtime_session()
            .agent_runtime_arn(&self.target.arn)
            .qualifier(&self.target.qualifier)
            .runtime_session_id(session)
            .client_token(stop_token(&self.target, session, stopped_use));
        let answer = protocol::wait(ctx, request.send()).await??;
        ensure(answer.runtime_session_id().is_none_or(|answered| answered == session), Code::Conflict)?;
        let is_success = answer.status_code().is_none_or(|status| (200..300).contains(&status));
        Ok(ensure(is_success, Code::ProviderUnavailable)?)
    }
}

/// The idempotency token of the stop of one use of a session: the same target, session and use always send the same one.
/// AgentCore answers a token it already processed without stopping anything, so a session that runs again needs another
/// token for its next stop.
#[doc(hidden)]
pub fn stop_token(target: &Target, session: &str, stopped_use: Option<&str>) -> String {
    let mut parts: Vec<Value> = vec![(&target.arn).into(), (&target.qualifier).into(), session.into()];
    parts.extend(stopped_use.map(Value::from));
    hex::encode(Sha256::digest(Value::Array(parts).to_json()))
}

#[async_trait]
impl Transport for AwsTransport {
    fn target(&self) -> &Target {
        &self.target
    }

    async fn invoke(&self, ctx: &Ctx, session: &str, control: &RuntimeControl) -> Result<Reply> {
        let body = protocol::request_body(ctx, session, control, &self.target)?;
        let bounded = ctx.with_timeout(protocol::control_timeout(&control.operation));
        let exchange = self.exchange(&bounded, session, control, body).await;
        exchange.map_err(|Failed { provider_code, error }| {
            protocol::failure(error, provider_code.as_deref(), &bounded, ctx)
        })
    }

    async fn stop(&self, ctx: &Ctx, session: &str, stopped_use: Option<&str>) -> Result<()> {
        let bounded = ctx.with_timeout(STOP_TIMEOUT);
        let stop = self.ask_to_stop(&bounded, session, stopped_use).await;
        stop.map_err(|Failed { provider_code, error }| {
            protocol::failure(error, provider_code.as_deref(), &bounded, ctx)
        })
    }
}
