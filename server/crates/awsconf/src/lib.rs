//! What every AWS SDK client of the server is configured with: its Region and credentials, the server's own HTTP client
//! below it, and how often and how long it tries.
//!
//! A client is made from an [`SdkConfig`]: [`load`] reads it from the environment, [`with_credentials`] takes what the
//! caller has. A call has no time limit but for connecting: it is `ctx.run(request.send())`, and the `Ctx` ends it.

mod client;
mod credentials;
mod signing;

use std::time::Duration;

use aws_config::BehaviorVersion;
use aws_config::environment::EnvironmentVariableRegionProvider;
use aws_config::meta::region::RegionProviderChain;
use aws_config::profile::ProfileFileRegionProvider;
use aws_config::retry::RetryConfig;
use aws_config::stalled_stream_protection::StalledStreamProtectionConfig;
use aws_config::timeout::TimeoutConfig;
use aws_smithy_async::rt::sleep::TokioSleep;
use aws_smithy_runtime_api::client::http::SharedHttpClient;
use aws_smithy_runtime_api::client::result::SdkError;

pub use aws_config::{Region, SdkConfig};
pub use aws_credential_types::Credentials;
pub use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider};
/// Reads the error code of a service's answer: `error.code()` of an [`SdkError`], None when no service answered.
pub use aws_smithy_types::error::metadata::ProvideErrorMetadata;
pub use client::{environment_http_client, http_client};
pub use credentials::kept;
pub use signing::{canonical_query, sign, signing_time};

/// The defaults of the SDK's clients, the same whatever release of the SDK is built in.
fn defaults() -> BehaviorVersion {
    BehaviorVersion::v2026_12_14()
}

/// No answer is waited for by the SDK's own measure: how long a call may take is its caller's `Ctx`. The HTTP client bounds
/// connecting by itself; stated here it gives credentials that come from a slow process or service their time.
fn timeouts() -> TimeoutConfig {
    TimeoutConfig::builder().connect_timeout(Duration::from_secs(30)).disable_read_timeout().build()
}

/// The configuration of the environment: credentials from variables, the profile (its keys, role, SSO session or
/// credential process), the container or the machine, and the Region from variables or the profile when the caller has
/// none. Nothing is asked of the network before a client needs credentials, and what is missing or wrong fails there.
pub async fn load(region: Option<&str>) -> SdkConfig {
    let loader = aws_config::defaults(defaults())
        .http_client(environment_http_client())
        .timeout_config(timeouts())
        .stalled_stream_protection(StalledStreamProtectionConfig::disabled());
    match region {
        Some(region) => loader.region(Region::new(region.to_owned())).load().await,
        // The SDK's own chain goes on to ask the machine's metadata service, which a developer's machine has not.
        None => {
            let environment = RegionProviderChain::first_try(EnvironmentVariableRegionProvider::new())
                .or_else(ProfileFileRegionProvider::new());
            loader.region(environment).load().await
        }
    }
}

/// The configuration of a caller that has the credentials, for a local service or a delegated session. Nothing is read
/// from the environment, and configurations that take the same HTTP client share its connections.
pub fn with_credentials(
    region: &str,
    credentials: impl ProvideCredentials + 'static,
    http_client: SharedHttpClient,
) -> SdkConfig {
    SdkConfig::builder()
        .behavior_version(defaults())
        .region(Region::new(region.to_owned()))
        .credentials_provider(SharedCredentialsProvider::new(credentials))
        .http_client(http_client)
        .timeout_config(timeouts())
        .stalled_stream_protection(StalledStreamProtectionConfig::disabled())
        .sleep_impl(TokioSleep::new())
        .build()
}

/// The same configuration for clients that send a call at most `attempts` times; with one, a failed call is not repeated.
pub fn with_attempts(config: &SdkConfig, attempts: u32) -> SdkConfig {
    let retries = config.retry_config().cloned().unwrap_or_else(RetryConfig::standard);
    config.to_builder().retry_config(retries.with_max_attempts(attempts)).build()
}

/// Whether what the call asked for may have happened although nobody said so: it got no answer, or none that can be read.
/// A call is also taken for sent when no connection was made, because an earlier attempt of it may have been.
pub fn outcome_unknown<E: ProvideErrorMetadata, R>(error: &SdkError<E, R>) -> bool {
    match error {
        SdkError::ConstructionFailure(_) => false,
        SdkError::ServiceError(_) => error.code().is_none(),
        _ => true,
    }
}
