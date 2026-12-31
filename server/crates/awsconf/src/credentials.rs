//! Credentials for what signs requests itself.

use std::time::{Duration, SystemTime};

use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, SharedCredentialsProvider, error, future};
use tokio::sync::Mutex;

/// Credentials that expire sooner are asked for again.
const MARGIN: Duration = Duration::from_secs(5 * 60);

/// The same credentials, asked for again only when they are about to expire. The SDK's clients keep theirs; whoever signs
/// requests itself asks a provider each time.
pub fn kept(provider: impl ProvideCredentials + 'static) -> SharedCredentialsProvider {
    SharedCredentialsProvider::new(Kept {
        provider: SharedCredentialsProvider::new(provider),
        last: Mutex::new(None),
    })
}

#[derive(Debug)]
struct Kept {
    provider: SharedCredentialsProvider,
    last: Mutex<Option<Credentials>>,
}

impl Kept {
    /// Callers that come while credentials are asked for wait for them.
    #[expect(clippy::disallowed_methods, reason = "compared with a credential's end")]
    async fn current(&self) -> Result<Credentials, error::CredentialsError> {
        let mut last = self.last.lock().await;
        if let Some(credentials) = last.as_ref()
            && credentials.expiry().is_none_or(|expiry| SystemTime::now() + MARGIN < expiry)
        {
            return Ok(credentials.clone());
        }
        let credentials = self.provider.provide_credentials().await?;
        *last = Some(credentials.clone());
        Ok(credentials)
    }
}

impl ProvideCredentials for Kept {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::new(self.current())
    }
}
