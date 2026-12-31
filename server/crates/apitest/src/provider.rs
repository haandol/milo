//! The identity provider of the API's tests.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use base::err;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use jsjson::{Object, Value, obj};
use ring::rand::SystemRandom;
use ring::rsa::{KeyPair, PublicKeyComponents};
use ring::signature::{KeyPair as _, RSA_PKCS1_SHA256};
use rsa::pkcs8::EncodePrivateKey;

/// An RSA key pair of the identity provider. It takes a moment to make: a test program makes each once.
pub struct Keys {
    id: String,
    pair: KeyPair,
}

impl Keys {
    /// A new key of 2048 bits.
    pub fn new(id: &str) -> Keys {
        let key = rsa::PrivateKey::new(&mut getrandom::SysRng, 2048).expect("a new key");
        let key = key.to_pkcs8_der().expect("a key that can be written");
        Keys { id: id.to_owned(), pair: KeyPair::from_pkcs8(key.as_bytes()).expect("a key to sign with") }
    }

    /// The public key as a JSON Web Key that signs RS256.
    pub fn jwk(&self) -> Object {
        let PublicKeyComponents::<Vec<u8>> { n, e } = self.pair.public_key().into();
        obj! {
            "kty" => "RSA", "n" => URL_SAFE_NO_PAD.encode(n), "e" => URL_SAFE_NO_PAD.encode(e),
            "kid" => self.id.as_str(), "alg" => "RS256", "use" => "sig",
        }
    }

    /// A compact JSON Web Token with this header and these claims, signed with RS256 whatever its header says.
    pub fn sign(&self, header: &Object, claims: &Object) -> String {
        let input = format!("{}.{}", segment(header), segment(claims));
        let mut signature = vec![0; self.pair.public().modulus_len()];
        self.pair
            .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), input.as_bytes(), &mut signature)
            .expect("a signature");
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

/// A part of a token: base64url of an object's JSON.
pub fn segment(value: &Object) -> String {
    URL_SAFE_NO_PAD.encode(value.to_json())
}

type Reply = Arc<dyn Fn(&Request<Bytes>) -> Result<Response<Body>, httpc::Error> + Send + Sync>;

/// The provider's endpoints: it answers each request with the reply set for its URL and keeps every request it saw. A
/// request to any other URL fails. Clones are the same provider.
#[derive(Clone, Default)]
pub struct IdentityProvider {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    replies: HashMap<String, Reply>,
    requests: Vec<Request<Bytes>>,
}

impl IdentityProvider {
    /// Sets the reply to a URL, in place of the one before.
    pub fn reply<F>(&self, url: &str, reply: F)
    where
        F: Fn(&Request<Bytes>) -> Result<Response<Body>, httpc::Error> + Send + Sync + 'static,
    {
        self.state().replies.insert(url.to_owned(), Arc::new(reply));
    }

    /// The requests seen so far.
    pub fn requests(&self) -> Vec<Request<Bytes>> {
        self.state().requests.clone()
    }

    /// The requests to one URL.
    pub fn requests_to(&self, url: &str) -> Vec<Request<Bytes>> {
        self.requests().into_iter().filter(|request| request.uri() == url).collect()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[async_trait]
impl httpc::Client for IdentityProvider {
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Body>, httpc::Error> {
        let reply = {
            let mut state = self.state();
            state.requests.push(request.clone());
            state.replies.get(&request.uri().to_string()).cloned()
        };
        // The reply is given without the lock, so it can look at the provider.
        reply.ok_or_else(|| httpc::Error::unsent(err!("unexpected provider request")))?(&request)
    }
}

/// An answer of 200 with a JSON body.
pub fn json(value: impl Into<Value>) -> Response<Body> {
    answer(200, "application/json", value.into().to_json())
}

/// An answer with this status and body, and this content type unless it is empty.
pub fn answer(status: u16, content_type: &str, body: impl Into<Bytes>) -> Response<Body> {
    let mut answer = Response::builder().status(status);
    if !content_type.is_empty() {
        answer = answer.header("content-type", content_type);
    }
    answer.body(Body::from(body)).expect("a status and a content type that can be sent")
}
