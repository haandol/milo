//! The sign-in with Cognito a test may give the fixture.

#[cfg(test)]
#[path = "identity_tests.rs"]
mod identity_tests;

use std::sync::Arc;

use access::auth::{Agent, Identity, Options};
use base::{Result, ResultExt};
use bytes::Bytes;
use http::{Request, Response, StatusCode, header};
use httpc::Body;
use platform::Clock;
use serde::Deserialize;
use store::Store;

/// The user pool of `MILO_FIXTURE_COGNITO`: its issuer, the client people sign in with, its managed login, where the
/// fixture is reached, the installation agent's client and subject, and the key set the pool signs its tokens with, which
/// the fixture answers itself in the pool's place.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Pool {
    issuer: String,
    client_id: String,
    domain: String,
    public_url: String,
    agent_client_id: String,
    agent_subject: String,
    jwks: jsjson::Value,
}

/// The sign-in with the pool this JSON describes.
pub fn identity(pool: &str, store: Arc<Store>, now: Clock) -> Result<Identity> {
    let pool: Pool = jsjson::decode(pool.as_bytes()).context("read MILO_FIXTURE_COGNITO")?;
    let key_set =
        Arc::new(KeySet { url: format!("{}/.well-known/jwks.json", pool.issuer), keys: pool.jwks.to_json() });
    Identity::new(Options {
        issuer: pool.issuer,
        client_id: pool.client_id,
        domain: pool.domain,
        public_url: pool.public_url,
        agent: Some(Agent { client_id: pool.agent_client_id, subject: pool.agent_subject }),
        now,
        client: Arc::new(move |request: Request<Bytes>| {
            let key_set = key_set.clone();
            async move { Ok(key_set.answer(&request)) }
        }),
        ..Options::new(store)
    })
}

/// The pool's key set, the one thing of the identity provider that is there.
struct KeySet {
    url: String,
    keys: String,
}

impl KeySet {
    fn answer(&self, request: &Request<Bytes>) -> Response<Body> {
        if request.uri() != self.url.as_str() {
            let mut missing = Response::new(Body::empty());
            *missing.status_mut() = StatusCode::NOT_FOUND;
            return missing;
        }
        let mut found = Response::new(Body::from(Bytes::from(self.keys.clone())));
        found.headers_mut().insert(header::CONTENT_TYPE, header::HeaderValue::from_static("application/json"));
        found
    }
}
