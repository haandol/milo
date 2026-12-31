//! The backend of an installation: an OpenAI model's inference profile, served through Amazon Bedrock's Responses API and
//! authenticated with the runtime's own AWS identity, so no OpenAI key exists anywhere in the runtime.

use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use aws_sdk_bedrock::types::InferenceProfileStatus;
use awsconf::{ProvideCredentials, SharedCredentialsProvider};
use base::ResultExt;
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, ensure};
use http::header::CONTENT_TYPE;
use http::{Request, Response};
use httpc::{Body, Client};
use regex::Regex;

use crate::Backend;
use crate::responses::provider_client;

/// The model a local runtime uses when none is configured; an installation sets its own.
pub const DEFAULT_MODEL: &str = "global.openai.gpt-6.1-sol";

/// An inference profile of an OpenAI model, which Bedrock serves through the Responses API the coding CLI calls.
static OPENAI_PROFILE: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[a-z]+(?:-[a-z]+)?\.openai\.[a-z0-9][a-z0-9.-]{0,99}$"));
static REGION: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[a-z]{2}(?:-[a-z]+)+-[0-9]$"));

/// The name Bedrock's Responses API is signed for.
const SIGNING_SERVICE: &str = "bedrock";

/// The Bedrock backend of the model gateway. AWS credentials are asked for only when the supervisor probes or forwards,
/// never when the backend is made, and never reach the task.
pub struct Model {
    model: String,
    region: String,
    endpoint: String,
    credentials: SharedCredentialsProvider,
    client: Arc<dyn Client>,
    profiles: aws_sdk_bedrock::Client,
}

impl Model {
    /// The backend for an OpenAI inference profile in an AWS Region, with the identity of the environment. Any other form
    /// of a Region or model is `not_ready`; there is no fallback model.
    pub async fn new(region: &str, model: &str) -> base::Result<Model> {
        let config = awsconf::load(Some(region)).await;
        let credentials = config.credentials_provider().ok_or(Code::NotReady)?;
        Model::with_identity(region, model, awsconf::kept(credentials), provider_client())
    }

    /// The backend with another identity, asked for before every request, and another way to AWS.
    #[doc(hidden)]
    pub fn with_identity(
        region: &str,
        model: &str,
        credentials: impl ProvideCredentials + 'static,
        client: Arc<dyn Client>,
    ) -> base::Result<Model> {
        ensure(REGION.is_match(region) && OPENAI_PROFILE.is_match(model), Code::NotReady)?;
        let credentials = SharedCredentialsProvider::new(credentials);
        let profiles_client = {
            let client = client.clone();
            awsconf::http_client(move |request| {
                let client = client.clone();
                async move { client.send(request).await }
            })
        };
        let config = awsconf::with_credentials(region, credentials.clone(), profiles_client);
        Ok(Model {
            model: model.to_owned(),
            region: region.to_owned(),
            endpoint: format!("https://bedrock-runtime.{region}.amazonaws.com/openai/v1/responses"),
            credentials,
            client,
            // A profile that cannot be confirmed now is unavailable.
            profiles: aws_sdk_bedrock::Client::new(&awsconf::with_attempts(&config, 1)),
        })
    }

    /// The inference profile this backend serves.
    pub fn model(&self) -> &str {
        &self.model
    }
}

#[async_trait]
impl Backend for Model {
    /// Confirms in one attempt that the inference profile exists as the configured model and is active; anything else is
    /// `tool_unavailable`.
    async fn probe(&self, ctx: &Ctx) -> base::Result<()> {
        let request = self.profiles.get_inference_profile().inference_profile_identifier(&self.model);
        let profile = ctx.run(request.send()).await;
        let is_served = matches!(profile, Ok(Ok(profile))
            if profile.inference_profile_id() == self.model && *profile.status() == InferenceProfileStatus::Active);
        ensure(is_served, Code::ToolUnavailable)
    }

    /// Signs the request with credentials it asks for anew and posts it. Nothing is signed or sent once the context
    /// ended.
    async fn respond(&self, ctx: &Ctx, request: Bytes) -> base::Result<Response<Body>> {
        ctx.check()?;
        let credentials =
            ctx.run(self.credentials.provide_credentials()).await?.context("the AWS credentials of the runtime")?;
        let mut request = Request::post(&self.endpoint)
            .header(CONTENT_TYPE, "application/json")
            .body(request)
            .context("a request of a model")?;
        awsconf::sign(&mut request, &credentials, &self.region, SIGNING_SERVICE, base::system_now())
            .context("sign a request of a model")?;
        Ok(ctx.run(self.client.send(request)).await??)
    }
}
