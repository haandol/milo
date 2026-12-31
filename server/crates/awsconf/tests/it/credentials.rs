//! Credentials that are kept for what signs requests itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::future;
use awsconf::{Credentials, ProvideCredentials};

/// Answers credentials that expire after `lifetime`, and fails the calls before `works_from`.
#[derive(Debug)]
struct Source {
    asked: Arc<AtomicUsize>,
    lifetime: Option<Duration>,
    works_from: usize,
}

impl ProvideCredentials for Source {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::new(async {
            tokio::task::yield_now().await;
            if self.asked.fetch_add(1, Ordering::Relaxed) < self.works_from {
                return Err(CredentialsError::provider_error("not now"));
            }
            #[expect(clippy::disallowed_methods, reason = "a credential's end")]
            let expiry = self.lifetime.map(|lifetime| SystemTime::now() + lifetime);
            Ok(Credentials::new("an-id", "a-key", None, expiry, "test"))
        })
    }
}

fn kept(lifetime: Option<Duration>, works_from: usize) -> (awsconf::SharedCredentialsProvider, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    (awsconf::kept(Source { asked: asked.clone(), lifetime, works_from }), asked)
}

#[tokio::test]
async fn credentials_are_asked_for_once_until_they_are_about_to_expire() {
    for (lifetime, expected) in [
        (None, 1),
        (Some(Duration::from_secs(3600)), 1),
        (Some(Duration::from_secs(299)), 3),
        (Some(Duration::ZERO), 3),
    ] {
        let (provider, asked) = kept(lifetime, 0);
        for _ in 0..3 {
            assert_eq!(provider.provide_credentials().await.unwrap().access_key_id(), "an-id");
        }
        assert_eq!(asked.load(Ordering::Relaxed), expected, "{lifetime:?}");
    }
}

#[tokio::test]
async fn callers_that_come_together_ask_once() {
    let (provider, asked) = kept(None, 0);
    let (first, second) = tokio::join!(provider.provide_credentials(), provider.provide_credentials());
    assert!(first.is_ok() && second.is_ok());
    assert_eq!(asked.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_failure_is_not_kept() {
    let (provider, _) = kept(None, 1);
    assert!(provider.provide_credentials().await.is_err());
    assert!(provider.provide_credentials().await.is_ok());
}
